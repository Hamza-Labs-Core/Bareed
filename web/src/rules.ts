import { recipients, roles, validId, type Folder } from "./graph";

export type Fields = Record<string, unknown>;
export interface Rule {
  id: string;
  sequence: number;
  displayName: string;
  isEnabled: boolean;
  isReadOnly: boolean;
  hasError: boolean;
  conditions?: Fields;
  exceptions?: Fields;
  actions?: Fields;
}
export interface Form {
  name: string;
  from: string;
  subject: string;
  read: boolean;
  folder: string;
  stop: boolean;
}
export const blank: Form = {
  name: "", from: "", subject: "", read: true, folder: "", stop: false,
};

export function record(value: unknown): value is Fields {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

// The single-rule response has its own metadata URL. Keep every other
// field (even ones we don't understand) in the optimistic concurrency check.
export function parseRule(value: unknown): Rule {
  if (!record(value)) throw new Error("Invalid rule");
  const { "@odata.context": context, ...rule } = value;
  return rule as unknown as Rule;
}
export function equal(a: unknown, b: unknown): boolean {
  if (Array.isArray(a) && Array.isArray(b))
    return a.length === b.length && a.every((v, i) => equal(v, b[i]));
  if (record(a) && record(b))
    return Object.keys(a).length === Object.keys(b).length &&
      Object.keys(a).every((k) => Object.hasOwn(b, k) && equal(a[k], b[k]));
  return a === b;
}
export function ordered(rules: Rule[]) {
  return new Set(rules.map((r) => r.id)).size === rules.length &&
    rules.every((r, i) => validId(r.id) && Number.isInteger(r.sequence) &&
      r.sequence > 0 && r.sequence < 2147483647 &&
      (!i || rules[i - 1].sequence < r.sequence));
}

export function destination(folders: Folder[], id: unknown) {
  if (!validId(id)) return;
  const matches = folders.filter((f) => f.id === id);
  const folder = matches[0];
  if (matches.length !== 1 || !text(folder.displayName)) return;
  const name = folder.displayName.normalize("NFKC").toLowerCase();
  if (!folders.some((f) => f !== folder && typeof f.displayName === "string" &&
      f.displayName.trim().normalize("NFKC").toLowerCase() === name)) return folder;
}
function folderId(id: unknown): id is string {
  return validId(id) && /^[A-Za-z0-9_+/-]+={0,2}$/.test(id) &&
    ![...roles, "msgfolderroot"].some((alias) => alias === id.toLowerCase());
}

export function normalFolder(f: Folder) {
  return folderId(f.id) && f.isHidden === false &&
    (f["@odata.type"] === undefined || f["@odata.type"] === "#microsoft.graph.mailFolder");
}

function eligible(folders: Folder[], f: Folder) {
  // A missing or aliased well-known lookup could make Deleted Items look
  // custom. Require a distinct, unambiguous mapping including Archive.
  const special = folders.filter((item) => item.role !== undefined);
  const root = special.find((item) => item.role === "inbox")?.parentFolderId;
  if (!folderId(root) || special.length !== roles.length ||
      !roles.every((role) => special.some((item) => item.role === role)) ||
      !special.every((item) => folderId(item.id) && item.id !== root &&
        folders.filter((other) => other.id === item.id).length === 1)) return false;
  return (f.role === "archive" || f.role === undefined) &&
    f.id !== root && f.parentFolderId === root && normalFolder(f) &&
    destination(folders, f.id) === f;
}
export function targets(folders: Folder[]) {
  return folders.filter((f) => eligible(folders, f));
}

const text = (s: unknown): s is string =>
  typeof s === "string" && !!s.trim() && s.trim() === s &&
  !/[\u0000-\u001f\u007f\u202a-\u202e\u2066-\u2069]/u.test(s);
function only(value: Fields, keys: string[]) {
  return Object.keys(value).every((key) => keys.includes(key));
}

export function validForm(form: Form, folders: Folder[]) {
  return text(form.name) && form.name.length <= 100 &&
    !!(form.from || form.subject) &&
    (!form.from || (text(form.from) && recipients(form.from)?.length === 1)) &&
    (!form.subject || (text(form.subject) && form.subject.length <= 255)) &&
    !!(form.read || form.folder) &&
    (!form.folder || folders.some((f) => f.id === form.folder && eligible(folders, f)));
}

// A closed schema. Even an unknown false/empty property is not writable.
// Never flatten lists, discard exceptions, or turn an empty filter into
// an automatic rule matching all incoming mail.
export function editable(rule: Rule, folders: Folder[]): Form | undefined {
  const { conditions, actions, exceptions } = rule;
  if (
    !only({ ...rule }, ["id", "sequence", "displayName", "isEnabled",
      "isReadOnly", "hasError", "conditions", "actions", "exceptions"]) ||
    rule.isReadOnly !== false || rule.hasError !== false ||
    typeof rule.isEnabled !== "boolean" ||
    !record(conditions) || !only(conditions, ["fromAddresses", "subjectContains"]) ||
    !record(actions) || !only(actions, ["markAsRead", "moveToFolder", "stopProcessingRules"]) ||
    (exceptions != null && (!record(exceptions) || Object.keys(exceptions).length))
  ) return;
  const { fromAddresses, subjectContains } = conditions;
  const { markAsRead, moveToFolder, stopProcessingRules } = actions;
  let from = "";
  if (fromAddresses !== undefined) {
    if (!Array.isArray(fromAddresses) || fromAddresses.length !== 1) return;
    const sender: unknown = fromAddresses[0];
    if (!record(sender) || !only(sender, ["emailAddress"])) return;
    const email = sender.emailAddress;
    if (!record(email) || !only(email, ["name", "address"]) ||
        (email.name != null && typeof email.name !== "string") || !text(email.address)) return;
    from = email.address;
  }
  let subject = "";
  if (subjectContains !== undefined) {
    if (!Array.isArray(subjectContains) || subjectContains.length !== 1 ||
        !text(subjectContains[0])) return;
    subject = subjectContains[0];
  }
  if ((moveToFolder !== undefined && !validId(moveToFolder)) ||
      (markAsRead !== undefined && typeof markAsRead !== "boolean") ||
      (stopProcessingRules !== undefined && typeof stopProcessingRules !== "boolean")) return;
  const form: Form = {
    name: rule.displayName, from, subject,
    read: markAsRead === true, folder: moveToFolder ?? "", stop: stopProcessingRules === true,
  };
  return validForm(form, folders) ? form : undefined;
}

export type Change =
  | { kind: "create"; form: Form }
  | { kind: "edit"; rule: Rule; form: Form }
  | { kind: "enable" | "disable" | "remove" | "earlier" | "later"; rule: Rule };

export function neighbor(rules: Rule[], rule: Rule, kind: "earlier" | "later") {
  return rules[rules.indexOf(rule) + (kind === "earlier" ? -1 : 1)];
}

// For edits, keep existing conditions and move targets required. This
// avoids guessing Graph's clearing semantics for nested properties.
export function fields(form: Form, rule?: Rule, before?: Form) {
  const patch: Fields = {};
  if (form.name !== before?.name) patch.displayName = form.name;
  const conditions = { ...rule?.conditions };
  if (form.subject && form.subject !== before?.subject)
    conditions.subjectContains = [form.subject];
  if (form.from && form.from !== before?.from)
    conditions.fromAddresses = recipients(form.from);
  if (!equal(conditions, rule?.conditions)) patch.conditions = conditions;
  const actions = { ...rule?.actions };
  if (form.folder) actions.moveToFolder = form.folder;
  if (form.read !== before?.read) actions.markAsRead = form.read;
  if (form.stop !== before?.stop) actions.stopProcessingRules = form.stop;
  if (!equal(actions, rule?.actions)) patch.actions = actions;
  return patch;
}
