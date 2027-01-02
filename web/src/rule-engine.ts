// On-demand folder rules. Matching follows src/rules.rs for the conditions and
// actions offered here. Anything unreadable or ambiguous is left alone.
import {
  GraphError,
  validId,
  wellKnownName,
  type Cursor,
  type Folder,
  type Graph,
} from "./graph";
import {
  containersOf,
  lineage,
  normalFolder,
  placedFolders,
  placesOf,
  withNested,
} from "./ruleFolders";

export const fields = ["sender", "to", "subject", "attachments"] as const;
const addressOps = ["equals", "domain"] as const;
const textOps = ["contains", "equals", "starts with", "ends with"] as const;
export type Field = (typeof fields)[number];
export type Op = (typeof addressOps)[number] | (typeof textOps)[number];
export const opsFor = (field: Field): readonly Op[] =>
  field === "subject"
    ? textOps
    : field === "attachments"
      ? ["equals"]
      : addressOps;
export interface Condition {
  field: Field;
  op: Op;
  value: string;
}
export interface Change {
  read?: boolean;
  flag?: boolean;
  move?: string;
}
export interface Rule {
  id: string;
  name: string;
  enabled: boolean;
  folder: string;
  mode: "all" | "any";
  conditions: Condition[];
  exceptions: Condition[];
  actions: Change;
  stop: boolean;
}

const maxRules = 100;
const maxConditions = 20;
export const maxValue = 500;
export const maxName = 300;
// A saved list always fits in a file that can be imported again. The difference
// is room for the folder names an export adds.
export const maxFile = 1024 * 1024;
const maxRuleBytes = 512 * 1024;
// Outlook's folder IDs are far shorter.
const maxFolderId = 1000;
export const maxPages = 4;
export const maxMessages = 200;

type Json = Record<string, unknown>;
const isObject = (v: unknown): v is Json =>
  typeof v === "object" && v !== null && !Array.isArray(v);
const only = (v: Json, keys: string[]) =>
  Object.keys(v).every((key) => keys.includes(key));

// The same set as avatar::is_confusable_email_char on the desktop: controls,
// invisible and bidi characters, full-width forms and letters that fold to ASCII.
const confusable =
  /[\p{Cc}\u00ad\u034f\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u2064\u2066-\u2069\ufeff\uff01-\uff5e\u3000\u2126\u212a\u212b\u017f]/u;
const bytes = (text: string) => new TextEncoder().encode(text).length;
// Unquoted addresses only: text between single dots, one @, then a domain whose
// labels hold at most 63 bytes and don't start or end with a hyphen. The editor,
// saved rules, imports and received mail all use this. A received address in any
// other form is unknown, neither a match nor a mismatch.
const dotted = /^[^\s\p{Cc}@<>(),;:"\\[\].]+(?:\.[^\s\p{Cc}@<>(),;:"\\[\].]+)*$/u;
const isDomain = (s: string) =>
  dotted.test(s) &&
  bytes(s) <= 253 &&
  s
    .split(".")
    .every(
      (label) =>
        bytes(label) <= 63 && !label.startsWith("-") && !label.endsWith("-"),
    );
function isAddress(s: string) {
  const at = s.indexOf("@");
  const local = s.slice(0, at);
  return (
    at > 0 &&
    dotted.test(local) &&
    bytes(local) <= 64 &&
    bytes(s) <= 254 &&
    isDomain(s.slice(at + 1))
  );
}
const trim = (s: string) =>
  s.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
// Lookalikes stay as received, so they never compare equal to ASCII letters.
const foldAddress = (s: string) =>
  Array.from(s, (c) => (confusable.test(c) ? c : c.toLowerCase())).join("");
// Unicode full case folding, one character at a time. Dotless i folds to itself.
const foldText = (s: string) =>
  Array.from(s, (c) =>
    c === "\u0131" ? c : c.toLowerCase().toUpperCase().toLowerCase(),
  ).join("");
function inDomain(address: string, domain: string) {
  const actual = address.slice(address.indexOf("@") + 1);
  return (
    !confusable.test(actual) && foldAddress(actual) === foldAddress(domain)
  );
}

/** A complete condition, or undefined when it can't be read exactly. */
export function condition(raw: unknown): Condition | undefined {
  if (!isObject(raw) || !only(raw, ["field", "op", "value"])) return;
  const field = fields.find((f) => f === raw.field);
  if (!field || typeof raw.value !== "string" || raw.value.length > maxValue)
    return;
  let value = trim(raw.value);
  if (field === "attachments") {
    value = value.toLowerCase();
    // Both operators mean the same for a yes or no answer.
    return (raw.op === "equals" || raw.op === "contains") &&
      (value === "yes" || value === "no")
      ? { field, op: "equals", value }
      : undefined;
  }
  const op = opsFor(field).find((o) => o === raw.op);
  if (!op || !value) return;
  if (field !== "subject") {
    if (op === "domain") value = value.replace(/^@+/, "");
    // An address that can never match would make an exception useless.
    if (
      confusable.test(value) ||
      !(op === "domain"
        ? value.includes(".") && isDomain(value)
        : isAddress(value))
    )
      return;
  }
  return { field, op, value };
}
function conditions(raw: unknown, least: number) {
  if (!Array.isArray(raw) || raw.length < least || raw.length > maxConditions)
    return;
  const list = raw.map(condition);
  return list.every((c) => c !== undefined) ? list : undefined;
}
/** A copy holding only known fields, or undefined when any part is unusable. */
export function readRule(raw: unknown): Rule | undefined {
  if (
    !isObject(raw) ||
    !only(raw, [
      "id",
      "name",
      "enabled",
      "folder",
      "mode",
      "conditions",
      "exceptions",
      "actions",
      "stop",
    ]) ||
    !validId(raw.id) ||
    !validId(raw.folder) ||
    typeof raw.name !== "string" ||
    !trim(raw.name) ||
    raw.name.length > maxName ||
    typeof raw.enabled !== "boolean" ||
    typeof raw.stop !== "boolean" ||
    (raw.mode !== "all" && raw.mode !== "any") ||
    !isObject(raw.actions) ||
    !only(raw.actions, ["read", "flag", "move"])
  )
    return;
  const when = conditions(raw.conditions, 1);
  const unless = conditions(raw.exceptions, 0);
  const { read, flag, move } = raw.actions;
  if (
    !when ||
    !unless ||
    (read !== undefined && typeof read !== "boolean") ||
    (flag !== undefined && typeof flag !== "boolean") ||
    (move !== undefined && (!validId(move) || move === raw.folder)) ||
    (read === undefined && flag === undefined && move === undefined)
  )
    return;
  return {
    id: raw.id,
    name: trim(raw.name),
    enabled: raw.enabled,
    folder: raw.folder,
    mode: raw.mode,
    conditions: when,
    exceptions: unless,
    actions: {
      ...(read === undefined ? {} : { read }),
      ...(flag === undefined ? {} : { flag }),
      ...(move === undefined ? {} : { move }),
    },
    stop: raw.stop,
  };
}

// Tab storage, one list for each account.
export const rulesKey = (account: string) => "bareed.rules.v1." + account;
export function hasRules(key: string) {
  try {
    return sessionStorage.getItem(key) !== null;
  } catch {
    return false;
  }
}
export function loadRules(key: string): { rules: Rule[]; damaged: boolean } {
  try {
    const data = sessionStorage.getItem(key);
    if (data === null) return { rules: [], damaged: false };
    const saved: unknown = JSON.parse(data);
    if (Array.isArray(saved) && saved.length <= maxRules) {
      const rules = saved.map(readRule);
      // A missing rule could have protected mail from a later one.
      if (
        rules.every((r) => r !== undefined) &&
        new Set(rules.map((r) => r.id)).size === rules.length
      )
        return { rules, damaged: false };
    }
  } catch {
    // Reported below.
  }
  return { rules: [], damaged: true };
}
export function saveRules(key: string, rules: Rule[]) {
  if (rules.length > maxRules) return false;
  try {
    if (rules.length) sessionStorage.setItem(key, JSON.stringify(rules));
    else sessionStorage.removeItem(key);
    return true;
  } catch {
    return false;
  }
}

/**
 * The folders a rule may act in or move to, top-level or nested. Deleted, Junk,
 * Drafts, Sent and Outbox are excluded, with everything inside them. If Outlook
 * didn't identify each of them, one could look like an ordinary folder, so none
 * is offered. Folders whose names or paths look the same can't be told apart, so
 * neither is offered. Nor is one whose name shows nothing, or only marks without
 * a letter to sit on, or has a control character or Braille blank, or anything
 * inside such a folder. Arabic may use direction marks, joiners and vowels.
 */
export const ruleFolders = placedFolders;

/**
 * Whether an answer about one folder is exactly the folder already known, and
 * still one that rules may use: visible, and not a search folder.
 */
const isSame = (now: unknown, folder: Folder) =>
  isObject(now) &&
  normalFolder(now as unknown as Folder) &&
  now.id === folder.id &&
  now.displayName === folder.displayName &&
  now.parentFolderId === folder.parentFolderId;

/**
 * A folder as a file records it. The desktop names a nested Outlook folder by
 * its path, joined with " / ". A top-level name can hold the same text, so such
 * records also carry the parts, and the role of the folder at the top. The
 * desktop ignores both.
 */
interface FileFolder {
  name: string;
  role: string;
  path?: string[];
  topRole?: string;
}
// IMAP accounts on the desktop join paths with "/" or, under INBOX, with ".".
const readsAsPath = (name: string) => /\/|^inbox\./i.test(name);
function fileFolders(folders: Folder[]) {
  const line = lineage(folders);
  const roleOf = (f: Folder) =>
    f.role === "inbox" || f.role === "archive" ? f.role : "";
  return (f: Folder): FileFolder => {
    const above = line(f);
    const path = above.map((p) => p.displayName);
    const name = path.join(" / ");
    return {
      name,
      role: roleOf(f),
      ...(path.length > 1 || readsAsPath(name)
        ? { path, topRole: above.length ? roleOf(above[0]) : "" }
        : {}),
    };
  };
}
// Desktop interchange, format "bareed-rules" version 1.
function interchange(rules: Rule[], folders: Folder[]) {
  const named: [string, FileFolder][] = [];
  const inFile = fileFolders(folders);
  for (const id of new Set(
    rules.flatMap((r) => [r.folder, r.actions.move ?? r.folder]),
  )) {
    const f = folders.find((f) => f.id === id);
    if (f)
      named.push([id, inFile(f)]);
  }
  return JSON.stringify({
    format: "bareed-rules",
    version: 1,
    folders: Object.fromEntries(named),
    templates: {},
    rules: rules.map(({ id: _, actions: { read, flag, move }, ...rule }) => ({
      ...rule,
      actions: [
        ...(read === undefined
          ? []
          : [{ type: read ? "mark read" : "mark unread" }]),
        ...(flag === undefined ? [] : [{ type: flag ? "flag" : "unflag" }]),
        ...(move === undefined ? [] : [{ type: "move", value: move }]),
      ],
    })),
  });
}
// The size of a list as an import leaves it: every rule off. Folder IDs don't
// count, because another mailbox has its own. An import therefore measures
// exactly what its export did.
const ruleBytes = (rules: Rule[]) =>
  bytes(
    interchange(
      rules.map((rule) => ({
        ...rule,
        enabled: false,
        folder: "",
        actions: {
          ...rule.actions,
          ...(rule.actions.move === undefined ? {} : { move: "" }),
        },
      })),
      [],
    ),
  );
/** Whether a list is too large to come back from its own export. */
const tooLarge = (rules: Rule[]) => ruleBytes(rules) > maxRuleBytes;
/** An oversized list can only get smaller or have rules turned off. */
export function mayReplace(old: Rule[], next: Rule[]) {
  if (!tooLarge(next) || ruleBytes(next) < ruleBytes(old)) return true;
  const off = (rules: Rule[]) =>
    JSON.stringify(rules.map((rule) => ({ ...rule, enabled: false })));
  return (
    off(old) === off(next) && next.every((r, i) => !r.enabled || old[i].enabled)
  );
}
/**
 * The file, or why there is none: it couldn't be imported here again, or a rule
 * uses a folder whose ID, or that of a folder above it, is listed twice. Either
 * name could be wrong, and an import elsewhere goes by name.
 */
export function exportRules(
  rules: Rule[],
  folders: Folder[],
): { text?: string; problem?: "exportLarge" | "exportFolders" } {
  const used = rules.flatMap((r) => [r.folder, r.actions.move ?? r.folder]);
  const places = placesOf(folders, used);
  const ids = new Set([...used, ...places.map((f) => f.id)]);
  const listed = folders.filter((f) => ids.has(f.id));
  if (new Set(listed.map((f) => f.id)).size !== listed.length)
    return { problem: "exportFolders" };
  const text = interchange(rules, folders);
  return tooLarge(rules) || bytes(text) > maxFile
    ? { problem: "exportLarge" }
    : { text };
}
function importOne(raw: unknown, place: (id: unknown) => string | undefined) {
  if (
    !isObject(raw) ||
    !only(raw, [
      "name",
      "enabled",
      "folder",
      "includeSubfolders",
      "mode",
      "conditions",
      "exceptions",
      "actions",
      "stop",
    ]) ||
    (raw.includeSubfolders ?? false) !== false ||
    typeof (raw.enabled ?? false) !== "boolean" ||
    !Array.isArray(raw.actions) ||
    raw.actions.length > 3
  )
    return;
  const actions: Change = {};
  for (const a of raw.actions) {
    if (!isObject(a) || !only(a, ["type", "value"])) return;
    if (a.type === "move") {
      const move = place(a.value);
      if (!move || actions.move) return;
      actions.move = move;
      continue;
    }
    const key =
      a.type === "mark read" || a.type === "mark unread"
        ? "read"
        : a.type === "flag" || a.type === "unflag"
          ? "flag"
          : undefined;
    if (!key || (a.value ?? "") !== "" || actions[key] !== undefined) return;
    actions[key] = a.type === "mark read" || a.type === "flag";
  }
  const when = conditions(raw.conditions, 1);
  if (!when || typeof raw.name !== "string") return;
  return readRule({
    id: crypto.randomUUID(),
    name: trim(raw.name) || when[0].value,
    // Nothing from a file acts until its owner turns it on.
    enabled: false,
    folder: place(raw.folder),
    mode: raw.mode ?? "all",
    conditions: when,
    exceptions: raw.exceptions ?? [],
    actions,
    stop: raw.stop ?? false,
  });
}
// Desktop mounted shared-mailbox folder IDs (`src/store/mailboxes.rs`) belong
// to another mailbox and must never fall back to this mailbox's folders.
const mountedId = (id: string) => id.startsWith("v1:shared:");
/**
 * Finds the folder a file means, or none. An ID this mailbox knows is that
 * folder only while its path and role are as exported. Names and roles stand in
 * for an ID only when the mailbox has no folder with it, and a name that could
 * be either a path or one folder's own name never does without its parts.
 */
async function placer(graph: Graph, file: Json, all: Folder[]) {
  const named = (file.folders ?? {}) as Json;
  const eligible = ruleFolders(all);
  const inFile = fileFolders(all);
  const record = (id: string) =>
    Object.hasOwn(named, id) ? named[id] : undefined;
  // A usable rule has one folder and at most three actions: read, flag, move.
  // The rest of the file can't make Bareed look up more than that.
  const wanted = (file.rules as unknown[]).flatMap((raw) =>
    isObject(raw) && Array.isArray(raw.actions) && raw.actions.length <= 3
      ? [
          raw.folder,
          ...raw.actions.map((a: unknown) =>
            isObject(a) && a.type === "move" ? a.value : undefined,
          ),
        ]
      : [],
  );
  const unlisted = [...new Set(wanted)].filter(
    (id): id is string =>
      validId(id) &&
      !mountedId(id) &&
      record(id) !== undefined &&
      !all.some((folder) => folder.id === id),
  );
  // Desktop IMAP accounts use names as IDs, and Outlook answers to some of those
  // names: INBOX is its Inbox. That is no folder ID. Accept it only for the role
  // the file gives it, and only if the answer is the listed folder of that role.
  const consistent = (id: string) => {
    const known = record(id);
    const role = wellKnownName(id);
    return !role || (isObject(known) && known.role === role);
  };
  const isAlias = (id: string, now: unknown) => {
    const role = wellKnownName(id);
    const listed = role && eligible.find((f) => f.role === role);
    return !!listed && isSame(now, listed);
  };
  // The listing skips excluded folders and has limits. One with this ID may
  // still be somewhere in there.
  const elsewhere = new Set<string>();
  for (let i = 0; i < unlisted.length; i += 3)
    await Promise.all(
      unlisted.slice(i, i + 3).map(async (id) => {
        try {
          if (
            id.length > maxFolderId ||
            !consistent(id) ||
            !isAlias(id, await graph.folder(id))
          )
            elsewhere.add(id);
        } catch (error) {
          if (!(
            error instanceof GraphError && [400, 404].includes(error.status)
          ))
            throw error;
          // Outlook has no such folder, or the ID isn't one of its own. Names
          // and roles decide then, but never for a well-known name: this
          // mailbox has just said that it doesn't answer to that one.
          if (wellKnownName(id)) elsewhere.add(id);
        }
      }),
    );
  return (id: unknown) => {
    if (!validId(id) || mountedId(id) || elsewhere.has(id)) return;
    const known = record(id);
    const same = all.find((f) => f.id === id);
    if (known === undefined)
      return same && eligible.includes(same) ? id : undefined;
    if (
      !isObject(known) ||
      typeof known.name !== "string" ||
      typeof (known.role ?? "") !== "string"
    )
      return;
    const { path, topRole } = known;
    const parts = path !== undefined || topRole !== undefined;
    if (
      parts &&
      (!Array.isArray(path) ||
        !path.every((p) => typeof p === "string") ||
        path.join(" / ") !== known.name ||
        (topRole !== "" && topRole !== "inbox" && topRole !== "archive") ||
        (known.role && (path.length !== 1 || topRole !== known.role)))
    )
      return;
    const fits = (f: Folder) => {
      const here = inFile(f);
      return (
        here.name === known.name &&
        (!parts ||
          (JSON.stringify(here.path ?? [here.name]) === JSON.stringify(path) &&
            (here.topRole ?? here.role) === topRole))
      );
    };
    // Inbox and Archive have the same role names on the desktop.
    const role = known.role || "";
    if (same)
      return eligible.includes(same) &&
        fits(same) &&
        (same.role ?? "") === role
        ? id
        : undefined;
    if (role) return eligible.find((f) => f.role === role)?.id;
    // Without its parts, this could be another folder that only reads the same.
    if (!parts && readsAsPath(known.name)) return;
    // Two folders with one name leave the target unknown.
    const matches = eligible.filter((f) => !f.role && fits(f));
    return matches.length === 1 ? matches[0].id : undefined;
  };
}
/**
 * Whole rules only. The rest are named, never trimmed down to fit. Returns null
 * for an unreadable file. Reads folders from Outlook and passes them to `found`.
 */
export async function importRules(
  graph: Graph,
  text: string,
  found: (folders: Folder[]) => void,
) {
  let file: unknown;
  try {
    file = JSON.parse(text);
  } catch {
    return null;
  }
  if (
    !isObject(file) ||
    !only(file, ["format", "version", "folders", "templates", "rules"]) ||
    file.format !== "bareed-rules" ||
    file.version !== 1 ||
    !isObject(file.folders ?? {}) ||
    !Array.isArray(file.rules) ||
    file.rules.length > maxRules
  )
    return null;
  const all = await withNested(graph, await graph.folders());
  found(all);
  const place = await placer(graph, file, all);
  const rules: Rule[] = [];
  const rejected: string[] = [];
  file.rules.forEach((raw: unknown, i) => {
    const rule = importOne(raw, place);
    if (rule) rules.push(rule);
    else
      rejected.push(
        isObject(raw) && typeof raw.name === "string" && trim(raw.name)
          ? trim(raw.name).slice(0, maxName)
          : "#" + (i + 1),
      );
  });
  return { rules, rejected };
}

// Messages.
type FlagStatus = "notFlagged" | "flagged" | "complete";
export interface Mail {
  id: string;
  changeKey: string;
  folder: string;
  draft: boolean;
  read: boolean;
  attachments: boolean;
  flag: FlagStatus;
  received: string;
  // Undefined means Outlook's answer didn't say, never that there is none.
  subject?: string;
  from?: string;
  to?: string[];
}
function address(raw: unknown) {
  const mail = isObject(raw) ? raw.emailAddress : undefined;
  return isObject(mail) &&
    typeof mail.address === "string" &&
    isAddress(mail.address)
    ? mail.address
    : undefined;
}
export function readMail(raw: unknown): Mail | undefined {
  if (
    !isObject(raw) ||
    !validId(raw.id) ||
    !validId(raw.changeKey) ||
    !validId(raw.parentFolderId) ||
    typeof raw.isDraft !== "boolean" ||
    typeof raw.isRead !== "boolean" ||
    typeof raw.hasAttachments !== "boolean" ||
    !isObject(raw.flag)
  )
    return;
  const status = raw.flag.flagStatus;
  if (status !== "notFlagged" && status !== "flagged" && status !== "complete")
    return;
  const to = Array.isArray(raw.toRecipients)
    ? raw.toRecipients.map(address)
    : undefined;
  return {
    id: raw.id,
    changeKey: raw.changeKey,
    folder: raw.parentFolderId,
    draft: raw.isDraft,
    read: raw.isRead,
    attachments: raw.hasAttachments,
    flag: status,
    received:
      typeof raw.receivedDateTime === "string" ? raw.receivedDateTime : "",
    subject:
      raw.subject === null
        ? ""
        : typeof raw.subject === "string"
          ? raw.subject
          : undefined,
    from: address(raw.from),
    to: to && to.every((a) => a !== undefined) ? to : undefined,
  };
}

function hit(c: Condition, mail: Mail): boolean | undefined {
  if (c.field === "attachments") return mail.attachments === (c.value === "yes");
  if (c.field === "subject") {
    if (mail.subject === undefined) return;
    const text = foldText(mail.subject);
    const wanted = foldText(c.value);
    return c.op === "contains"
      ? text.includes(wanted)
      : c.op === "starts with"
        ? text.startsWith(wanted)
        : c.op === "ends with"
          ? text.endsWith(wanted)
          : text === wanted;
  }
  const test = (a: string) =>
    c.op === "domain"
      ? inDomain(a, c.value)
      : foldAddress(a) === foldAddress(c.value);
  return c.field === "sender"
    ? mail.from === undefined
      ? undefined
      : test(mail.from)
    : mail.to?.some(test);
}
const some = (hits: (boolean | undefined)[]) =>
  hits.includes(true) ? true : hits.includes(undefined) ? undefined : false;
const every = (hits: (boolean | undefined)[]) =>
  hits.includes(false) ? false : hits.includes(undefined) ? undefined : true;
function matches(rule: Rule, mail: Mail): boolean | undefined {
  const test = (c: Condition) => hit(c, mail);
  const when = (rule.mode === "any" ? some : every)(rule.conditions.map(test));
  const except = some(rule.exceptions.map(test));
  return every([when, except === undefined ? undefined : !except]);
}

type Decision =
  | { kind: "none" | "noop" | "incomplete" | "conflict" }
  | { kind: "change"; change: Change; rules: string[] };
/** What the rules, in order, do to a message as it is now. */
export function decide(rules: Rule[], mail: Mail): Decision {
  const wanted: Change = {};
  const names: string[] = [];
  for (const rule of rules) {
    const matched = matches(rule, mail);
    // A rule that can't be decided might have stopped the ones after it.
    if (matched === undefined) return { kind: "incomplete" };
    if (!matched) continue;
    const { move } = rule.actions;
    if (move && wanted.move && move !== wanted.move)
      return { kind: "conflict" };
    Object.assign(wanted, rule.actions);
    names.push(rule.name);
    if (rule.stop) break;
  }
  if (!names.length) return { kind: "none" };
  const change: Change = {};
  if (wanted.read !== undefined && wanted.read !== mail.read)
    change.read = wanted.read;
  if (wanted.flag !== undefined && wanted.flag !== (mail.flag === "flagged"))
    change.flag = wanted.flag;
  if (wanted.move !== undefined && wanted.move !== mail.folder)
    change.move = wanted.move;
  return Object.keys(change).length
    ? { kind: "change", change, rules: names }
    : { kind: "noop" };
}

// Preview, then run.
export class RuleError extends Error {
  constructor(readonly reason: "noRules" | "folders") {
    super("Rules can't run");
  }
}
export interface Item {
  mail: Mail;
  change: Change;
  rules: string[];
}
export interface Preview {
  // Every folder at that moment, to name the ones below without ambiguity.
  folders: Folder[];
  source: Folder;
  targets: Folder[];
  items: Item[];
  scanned: number;
  truncated: boolean;
  drafts: number;
  none: number;
  noop: number;
  incomplete: number;
  conflict: number;
}
/** Reads only. Nothing in here may change the mailbox. */
export async function previewRules(
  graph: Graph,
  rules: Rule[],
  folder: string,
  found: (folders: Folder[]) => void,
): Promise<Preview> {
  const active = rules.filter((r) => r.enabled && r.folder === folder);
  if (!active.length) throw new RuleError("noRules");
  const all = await withNested(graph, await graph.folders());
  // The caller's list may be older than the names this preview is about.
  found(all);
  const folders = ruleFolders(all);
  const source = folders.find((f) => f.id === folder);
  const wanted = new Set(active.flatMap((r) => r.actions.move ?? []));
  const targets = folders.filter((f) => wanted.has(f.id));
  if (!source || targets.length !== wanted.size) throw new RuleError("folders");
  const result: Preview = {
    folders: all,
    source,
    targets,
    items: [],
    scanned: 0,
    truncated: false,
    drafts: 0,
    none: 0,
    noop: 0,
    incomplete: 0,
    conflict: 0,
  };
  const seen = new Set<string>();
  let cursor: Cursor | undefined;
  for (let page = 0; page < maxPages; page++) {
    const batch = await graph.scan(folder, cursor);
    if (!Array.isArray(batch.value)) throw new Error("Unexpected mail page");
    for (const raw of batch.value) {
      const mail = readMail(raw);
      // New mail can push a message onto the next page as well.
      if (mail && seen.has(mail.id)) continue;
      if (result.scanned === maxMessages) {
        result.truncated = true;
        break;
      }
      result.scanned++;
      if (mail) seen.add(mail.id);
      if (!mail || mail.folder !== folder) result.incomplete++;
      else if (mail.draft) result.drafts++;
      else {
        const decision = decide(active, mail);
        if (decision.kind === "change")
          result.items.push({
            mail,
            change: decision.change,
            rules: decision.rules,
          });
        else result[decision.kind]++;
      }
    }
    cursor = batch.next;
    if (!cursor || result.truncated) break;
  }
  if (cursor) result.truncated = true;
  return result;
}

export type Outcome =
  | "applied"
  | "skipped"
  | "refused"
  | "partial"
  | "uncertain"
  | "uncertainMove"
  | "notAttempted";
export type Stop =
  | "user"
  | "busy"
  | "changed"
  | "throttled"
  | "expired"
  | "failure";
const signature = (mail: Mail) => JSON.stringify(mail);
function stopFor(error: unknown): Stop {
  const status = error instanceof GraphError ? error.status : undefined;
  return status === 401
    ? "expired"
    : status === 429
      ? "throttled"
      : "failure";
}
// Status 0 is a token failure before anything left the browser. Other errors,
// including timeouts and server errors, say nothing about what Outlook did.
const refused = (error: unknown) =>
  error instanceof GraphError &&
  (error.status === 0 ||
    (error.status >= 400 && error.status < 500 && error.status !== 408));

const missing = (error: unknown) =>
  error instanceof GraphError && error.status === 404;
/**
 * Whether folders are still what the preview named: same ID, name, place and,
 * for Inbox and Archive, role. One small read each, three at a time, never a
 * full listing.
 */
async function unchanged(graph: Graph, folders: Folder[]) {
  for (let i = 0; i < folders.length; i += 3) {
    const held = await Promise.all(
      folders.slice(i, i + 3).map(async (f) => {
        try {
          return isSame(await graph.folder(f.role ?? f.id), f);
        } catch (error) {
          if (missing(error)) return false;
          throw error;
        }
      }),
    );
    if (!held.every(Boolean)) return false;
  }
  return true;
}

const spent = new WeakSet<Preview>();
/**
 * Applies one preview once, a message at a time. Mutations are never retried.
 * The first refusal or unverified answer ends the run.
 */
export function runRules(
  graph: Graph,
  lockName: string,
  preview: Preview,
  report: (outcomes: Outcome[]) => void,
  stopped: () => boolean,
): Promise<Stop | undefined> {
  if (spent.has(preview)) return Promise.resolve("busy");
  spent.add(preview);
  const outcomes = preview.items.map((): Outcome => "notAttempted");
  const set = (i: number, outcome: Outcome) => {
    outcomes[i] = outcome;
    report([...outcomes]);
  };
  report([...outcomes]);
  // Other tabs with this account share the mailbox.
  return navigator.locks.request(
    lockName,
    { ifAvailable: true },
    async (lock): Promise<Stop | undefined> => {
      if (!lock) return "busy";
      try {
        const places = placesOf(
          preview.folders,
          [preview.source, ...preview.targets].map((f) => f.id),
        );
        // Only the folders above those are opened again.
        const now = ruleFolders(
          await withNested(
            graph,
            await graph.folders(),
            containersOf(
              preview.folders,
              [preview.source, ...preview.targets].map((f) => f.id),
            ),
          ),
        );
        if (
          places.some(
            (f) =>
              !now.some(
                (n) =>
                  n.id === f.id &&
                  n.role === f.role &&
                  n.parentFolderId === f.parentFolderId &&
                  n.displayName === f.displayName,
              ),
          )
        )
          return "changed";
      } catch (error) {
        return stopFor(error);
      }
      for (const [i, { mail, change }] of preview.items.entries()) {
        if (stopped()) return "user";
        const places = [
          preview.source,
          ...preview.targets.filter((f) => f.id === change.move),
        ];
        // What holds a nested folder can be deleted, moved or renamed too.
        const above = placesOf(
          preview.folders,
          places.map((f) => f.id),
        ).filter((f) => !places.some((place) => place.id === f.id));
        let current: Mail | undefined;
        try {
          if (!(await unchanged(graph, above))) return "changed";
          // At most three reads, together, right before the first write.
          const [raw, held] = await Promise.all([
            graph.inspect(mail.id).catch((error) => {
              if (!missing(error)) throw error;
            }),
            unchanged(graph, places),
          ]);
          if (!held) return "changed";
          current = readMail(raw);
        } catch (error) {
          return stopFor(error);
        }
        if (!current || signature(current) !== signature(mail)) {
          set(i, "skipped");
          continue;
        }
        if (stopped()) return "user";
        const expected: Mail = {
          ...mail,
          read: change.read ?? mail.read,
          flag:
            change.flag === undefined
              ? mail.flag
              : change.flag
                ? "flagged"
                : "notFlagged",
        };
        const marks = change.read !== undefined || change.flag !== undefined;
        if (marks) {
          let updated: Mail | undefined;
          try {
            updated = readMail(
              await graph.update(mail.id, {
                ...(change.read === undefined ? {} : { isRead: change.read }),
                ...(change.flag === undefined
                  ? {}
                  : { flag: { flagStatus: expected.flag } }),
              }),
            );
          } catch (error) {
            set(i, refused(error) ? "refused" : "uncertain");
            return stopFor(error);
          }
          if (
            !updated ||
            updated.id !== mail.id ||
            updated.folder !== mail.folder ||
            updated.draft ||
            (change.read !== undefined && updated.read !== change.read) ||
            (change.flag !== undefined && updated.flag !== expected.flag)
          ) {
            set(i, "uncertain");
            return "failure";
          }
          // Something else changed it meanwhile. It may no longer match.
          if (
            change.move &&
            signature({ ...updated, changeKey: "" }) !==
              signature({ ...expected, changeKey: "" })
          ) {
            set(i, "partial");
            return "changed";
          }
          if (change.move) {
            // The mark took time. Look at the folders again before the move.
            try {
              if (!(await unchanged(graph, [...above, ...places]))) {
                set(i, "partial");
                return "changed";
              }
            } catch (error) {
              set(i, "partial");
              return stopFor(error);
            }
          }
        }
        if (change.move) {
          let moved: Mail | undefined;
          try {
            moved = readMail(await graph.move(mail.id, change.move));
          } catch (error) {
            set(
              i,
              refused(error)
                ? marks
                  ? "partial"
                  : "refused"
                : marks
                  ? "uncertainMove"
                  : "uncertain",
            );
            return stopFor(error);
          }
          if (
            !moved ||
            moved.id !== mail.id ||
            moved.folder !== change.move ||
            moved.draft ||
            moved.read !== expected.read ||
            moved.flag !== expected.flag
          ) {
            set(i, marks ? "uncertainMove" : "uncertain");
            return "failure";
          }
        }
        set(i, "applied");
      }
    },
  );
}
