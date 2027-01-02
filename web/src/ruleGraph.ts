import type { AccountInfo } from "@azure/msal-browser";
import { Graph, GraphError, validId, type Folder } from "./graph";
import { containersOf, normalFolder, placesOf, withNested } from "./ruleFolders";
import {
  editable, equal, fields, neighbor, ordered, parseRule, record, validForm,
  type Change, type Fields, type Rule,
} from "./rules";

const path = "/mailFolders/inbox/messageRules";
const item = (id: string) => path + "/" + encodeURIComponent(id);

export class RuleReader extends Graph {
  constructor(token: () => Promise<string>, private account: AccountInfo) {
    super(token);
  }

  async list() {
    const rules: Rule[] = [];
    const seen = new Set<string>();
    let url = "https://graph.microsoft.com/v1.0/me" + path;
    while (url) {
      // Preserve opaque paging parameters but only follow this Inbox
      // collection. Graph may expand /me to the current user resource.
      const next = new URL(url);
      const match = /^\/v1\.0\/(?:me|users\/([^/]+)|users\('([^'/]+)'\))\/mailFolders(?:\/inbox|\('inbox'\))\/messageRules$/i.exec(next.pathname);
      const id = match?.[1] ?? match?.[2];
      if (!match || (id && ![this.account.localAccountId, this.account.username]
            .includes(decodeURIComponent(id))) ||
          seen.has(next.href) || seen.size >= 1000)
        throw new Error("Invalid rules continuation");
      seen.add(next.href);
      const page: unknown = await (await this.request(next.href)).json();
      if (!record(page) || !Array.isArray(page.value))
        throw new Error("Invalid rule list");
      rules.push(...page.value.map(parseRule));
      const link = page["@odata.nextLink"];
      if (link != null && !validId(link)) throw new Error("Invalid next page");
      url = link ?? "";
    }
    return rules.sort((a, b) => a.sequence - b.sequence);
  }

  async live(id: string) {
    return parseRule(await (await this.request(item(id))).json());
  }
}

interface Plan {
  id?: string;
  body?: Fields;
  order: string[];
  expected?: Rule;
}

function plan(rules: Rule[], folders: Folder[], change: Change): Plan | undefined {
  if (!ordered(rules)) return;
  const order = rules.map((r) => r.id);
  if (change.kind === "create") {
    if (!validForm(change.form, folders)) return;
    const body = {
      ...fields(change.form), sequence: (rules.at(-1)?.sequence ?? 0) + 1,
      isEnabled: false,
    };
    const expected = { ...body, id: "", isReadOnly: false, hasError: false } as Rule;
    return { body, order, expected };
  }
  const { rule, kind } = change;
  const before = editable(rule, folders);
  if (!before || !rules.includes(rule)) return;
  const { id } = rule;
  if (kind === "remove") return { id, order: order.filter((v) => v !== id) };
  let body: Fields;
  if (kind === "edit") {
    const { form } = change;
    if (!validForm(form, folders) || (before.from && !form.from) ||
        (before.subject && !form.subject) || (before.folder && !form.folder)) return;
    body = fields(form, rule, before);
  } else if (kind === "earlier" || kind === "later") {
    const other = neighbor(rules, rule, kind);
    if (!other || !editable(other, folders)) return;
    const i = rules.indexOf(rule), j = rules.indexOf(other);
    [order[i], order[j]] = [order[j], order[i]];
    body = { sequence: other.sequence };
  } else {
    body = { isEnabled: kind === "enable" };
  }
  const expected = { ...rule, ...body };
  if (equal(expected, rule) || !editable(expected, folders)) return;
  return { id, body, order, expected };
}

function verified(p: Plan, id: string, rules: Rule[], folders: Folder[]) {
  if (!ordered(rules) || !equal(
    rules.map((r) => r.id), p.id ? p.order : [...p.order, id],
  )) return false;
  if (!p.expected) return true; // deletion, confirmed by the full list
  const saved = rules.find((r) => r.id === id);
  const wanted = editable(p.expected, folders);
  if (!saved || !wanted || saved.isEnabled !== p.expected.isEnabled) return false;
  const actual = editable(saved, folders);
  if (!actual) return false;
  // Outlook can change address casing on readback. Never normalize
  // non-ASCII characters, subjects, rule names or preflight snapshots.
  const conditions = p.body?.conditions;
  if (record(conditions) && conditions.fromAddresses &&
      /^[\x00-\x7f]+$/.test(actual.from) && /^[\x00-\x7f]+$/.test(wanted.from) &&
      actual.from.toLowerCase() === wanted.from.toLowerCase())
    return equal({ ...actual, from: wanted.from }, wanted);
  return equal(actual, wanted);
}

export type Outcome = "conflict" | "rejected" | "unknown" | "reloadFailed" | "verified" | "mailFolders";
export interface Result {
  outcome: Outcome;
  rules?: Rule[];
  expired?: boolean;
}
export function expired(error: unknown) {
  return error instanceof GraphError && [401, 403].includes(error.status);
}
function conflict(error: unknown) {
  return error instanceof GraphError && [404, 409, 412].includes(error.status);
}

export class RuleWriter extends Graph {
  async change(
    reader: RuleReader, mail: Graph, rules: Rule[], folders: Folder[], change: Change,
  ): Promise<Result> {
    const p = plan(rules, folders, change);
    if (!p) return { outcome: "conflict" };

    // Nothing above or in this preflight can send a mutation. Compare the
    // complete ordered snapshot and an independent GET of the target.
    try {
      const destinations = [
        p.expected?.actions?.moveToFolder,
        "rule" in change && change.rule.actions?.moveToFolder,
        (change.kind === "earlier" || change.kind === "later") &&
          neighbor(rules, change.rule, change.kind).actions?.moveToFolder,
      ].filter(validId);
      if (destinations.length) {
        // A nested destination also depends on every folder above it. Open only
        // those again, never the destination itself, then check each one.
        const places = placesOf(folders, destinations);
        const fresh = await withNested(mail, await mail.folders(true),
          containersOf(folders, destinations));
        if (!plan(rules, fresh, change)) return { outcome: "conflict" };
        // An immutable ID survives moving the folder under Deleted Items.
        // Check its current parent independently of the paged root listing.
        const root = await mail.ruleFolder("msgfolderroot");
        if (destinations.some((id) => !places.some((f) => f.id === id)))
          return { outcome: "conflict" };
        for (const old of places) {
          const f = fresh.find((f) => f.id === old.id);
          if (!f || old.displayName !== f.displayName || old.role !== f.role ||
              old.listedIn !== f.listedIn || old.parentFolderId !== f.parentFolderId ||
              old.parentFolderId !== (old.listedIn ?? root.id))
            return { outcome: "conflict" };
          const live = await mail.ruleFolder(old.id);
          if (!normalFolder(live) || live.id !== old.id || live.displayName !== old.displayName ||
              live.parentFolderId !== old.parentFolderId)
            return { outcome: "conflict" };
        }
      }
    } catch (error) {
      // These reads use the normal mail token. A mail challenge must
      // neither revoke the rule grants nor suggest requesting them again.
      return { outcome: conflict(error) ? "conflict" : "mailFolders" };
    }
    try {
      if (!equal(await reader.list(), rules) ||
          ("rule" in change && !equal(await reader.live(change.rule.id), change.rule)))
        return { outcome: "conflict" };
    } catch (error) {
      return { outcome: conflict(error) ? "conflict" : "rejected", expired: expired(error) };
    }

    let id = p.id;
    let outcome: Outcome = "unknown";
    try {
      const method = !id ? "POST" : p.body ? "PATCH" : "DELETE";
      const response = await this.request(id ? item(id) : path, method, p.body);
      if (method === "DELETE") {
        if (response.status === 204) outcome = "reloadFailed";
      } else if (response.status === (id ? 200 : 201)) {
        const saved: unknown = await response.json();
        if (record(saved) && validId(saved.id) &&
            (id ? saved.id === id : !p.order.includes(saved.id))) {
          id = saved.id;
          outcome = "reloadFailed";
        }
      }
    } catch (error) {
      if (expired(error)) return { outcome: "rejected", expired: true };
      if (conflict(error)) return { outcome: "conflict" };
      if (error instanceof GraphError &&
          error.status >= 400 && error.status < 500 && error.status !== 408)
        return { outcome: "rejected" };
      // A timeout, 5xx or lost response may have committed. Never resend.
    }

    // Reload outside the write boundary, even after an ambiguous response.
    try {
      const fresh = await reader.list();
      if (outcome === "reloadFailed" && id && verified(p, id, fresh, folders))
        return { outcome: "verified", rules: fresh };
      return { outcome: "unknown", rules: fresh };
    } catch (error) {
      return { outcome, expired: expired(error) };
    }
  }
}
