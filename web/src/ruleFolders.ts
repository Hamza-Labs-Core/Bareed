import { isFolderId, type Folder } from "./graph";
import { ruleLabels } from "./rules-labels";

export const text = (s: unknown): s is string =>
  typeof s === "string" && !!s.trim() && s.trim() === s &&
  !/[\u0000-\u001f\u007f\u202a-\u202e\u2066-\u2069]/u.test(s);

/**
 * What a folder name looks like: no case, width, spacing, apostrophe style or
 * hidden characters. One of those can keep a letter and its mark apart, so the
 * name is composed again without them. The Braille blank looks like a space.
 */
const nameKey = (name: unknown) =>
  typeof name === "string"
    ? name
        .normalize("NFKC")
        .replace(/[\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}]/gu, "")
        .replace(/[\u2018\u2019\u02bc\u2032]/g, "'")
        .toLowerCase()
        .normalize("NFKC")
        .replace(/[\s\u2800]+/g, " ")
        .trim()
    : "";

// Beside a word, a number can be drawn on either side whatever side it was typed
// on: "12 Work" and "Work 12" look the same in a right-to-left page. Two names
// are told apart only if their numbers sit in the same places.
const wordsAndNumbers = (key: string): string[] =>
  key.match(/\p{N}+|[\p{L}\p{M}]+/gu) ?? [];
const isNumber = (part: string) => /^\p{N}/u.test(part);
function numberless(key: string) {
  const parts = wordsAndNumbers(key);
  return JSON.stringify([
    parts.filter((part) => !isNumber(part)),
    parts.filter(isNumber).sort(),
  ]);
}
const places = (key: string) =>
  wordsAndNumbers(key)
    .map((part) => (isNumber(part) ? "0" : "a"))
    .join("");

// Count the entire listing, including folders that can't be move targets.
export function distinctFolders(folders: Folder[]) {
  const tally = (list: string[]) => {
    const counts = new Map<string, number>();
    for (const item of list) counts.set(item, (counts.get(item) ?? 0) + 1);
    return counts;
  };
  const ids = tally(folders.map((f) => f.id));
  const names = tally(folders.map((f) => nameKey(f.displayName)));
  const layouts = new Map<string, Set<string>>();
  for (const key of names.keys()) {
    const group = numberless(key);
    const same = layouts.get(group) ?? new Set<string>();
    layouts.set(group, same.add(places(key)));
  }
  return folders.filter((f) => {
    const key = nameKey(f.displayName);
    return isFolderId(f.id) && ids.get(f.id) === 1 &&
      text(f.displayName) && !/[\u0080-\u009f\u2800]/.test(f.displayName) &&
      /[^\p{M}\s]/u.test(key) && names.get(key) === 1 &&
      layouts.get(numberless(key))?.size === 1;
  });
}

// On-demand rules translate standard folders. Inbox rules show Outlook's
// names, even for standard folders. Either can look like a placeholder or
// an already marked label, so reserve both suffixes before adding any marks.
export function folderLabels(
  all: Folder[],
  resolved: Folder[],
  lang: string,
  placeholders: string[],
  folderName: (f: Folder) => string = (f) => f.displayName,
) {
  const r = lang === "ar" ? ruleLabels.ar : ruleLabels.en;
  const marks = [r.standardFolder, r.customFolder].map((s) => nameKey(s.replace("{0}", "")));
  const reserved = new Set(placeholders.map(nameKey));
  const standard = new Set(all.filter((f) => f.role).map((f) => nameKey(folderName(f))));
  const custom = new Set(all.filter((f) => !f.role).map((f) => nameKey(folderName(f))));
  return new Map(resolved.map((f) => {
    // Direction marks could still reorder the words. Only the shown name
    // loses them. Checks and exports use the name as Outlook gave it.
    const name = folderName(f).replace(/[\u061c\u200e\u200f]/g, "");
    const key = nameKey(name);
    const mark = reserved.has(key) || marks.some((suffix) => key.endsWith(suffix)) ||
      (f.role ? custom : standard).has(key);
    const template = f.role ? r.standardFolder : r.customFolder;
    return [f.id, mark ? template.replace("{0}", () => name) : name] as const;
  }));
}
