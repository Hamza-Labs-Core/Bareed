import { isFolderId, sameFolder, type Attempts, type Cursor, type Folder, type Graph, type Role } from "./graph";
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

// The folders rules never read from, move to or look inside.
const excluded: readonly Role[] = [
  "deleteditems",
  "junkemail",
  "drafts",
  "sentitems",
  "outbox",
];
export const isSearchFolder = (f: Folder) =>
  f["@odata.type"] === "#microsoft.graph.mailSearchFolder";
/** Whether two top-level lists are the same as far as rules can tell. */
export const sameListing = (a: Folder[], b: Folder[]) =>
  a.length === b.length && a.every((f, i) =>
    sameFolder(f, b[i]) && f.role === b[i].role && f.unclear === b[i].unclear &&
    f.childFolderCount === b[i].childFolderCount);
/** An ordinary folder that Outlook says is visible. Silence doesn't count. */
export function normalFolder(f: Folder) {
  return isFolderId(f.id) && f.isHidden === false &&
    (f["@odata.type"] === undefined || f["@odata.type"] === "#microsoft.graph.mailFolder");
}

/**
 * The mailbox root, or undefined unless Outlook identified Inbox and every
 * excluded folder, and described each well-known folder in one way. Otherwise
 * one of them could look like an ordinary folder.
 */
export function mailRoot(folders: Folder[]) {
  const special = folders.filter((f) => f.role);
  const root = special.find((f) => f.role === "inbox")?.parentFolderId;
  return isFolderId(root) &&
    excluded.every((role) => special.some((f) => f.role === role)) &&
    special.every((f) => isFolderId(f.id) && f.id !== root && !f.unclear) &&
    new Set(special.map((f) => f.id)).size === special.length
    ? root
    : undefined;
}

/** From the top-level folder down to the given one. Empty if a link is missing. */
export function lineage(folders: Folder[]) {
  const byId = new Map(folders.map((f) => [f.id, f]));
  return (folder: Folder) => {
    const line = [folder];
    while (line[0].listedIn !== undefined) {
      const parent = byId.get(line[0].listedIn);
      if (!parent || line.includes(parent)) return [];
      line.unshift(parent);
    }
    return line;
  };
}
/** Every folder that decides where these IDs are, each once. */
export function placesOf(folders: Folder[], ids: Iterable<string>) {
  const line = lineage(folders);
  const wanted = new Set(ids);
  return [...new Set(folders.filter((f) => wanted.has(f.id)).flatMap(line))];
}
/** The folders above these IDs. The ones named are only in it if they hold another. */
export function containersOf(folders: Folder[], ids: Iterable<string>) {
  const line = lineage(folders);
  const wanted = new Set(ids);
  return new Set(folders.filter((f) => wanted.has(f.id))
    .flatMap((f) => line(f).slice(0, -1).map((p) => p.id)));
}

// Outlook allows four requests at a time for each mailbox. Stay below that.
const atOnce = 3;
const maxDepth = 10;
const maxRequests = 100;
const maxNested = 1000;
// Every walk of a mailbox shares these places, whichever window, preview,
// import, run or change started it. The sidebar has its own.
interface Places {
  free: number;
  queue: (() => void)[];
}
const places = new WeakMap<Graph, Places>();
/**
 * Waits in line for a place and resolves to the function that gives it back. A
 * walk that is ended by `signal` leaves the line at once. A place is only ever
 * held during one request and its retry, which have time limits, so the line
 * always moves.
 */
async function takePlace(graph: Graph, signal: AbortSignal) {
  signal.throwIfAborted();
  const shared = places.get(graph) ?? { free: atOnce, queue: [] };
  places.set(graph, shared);
  if (shared.free > 0) shared.free--;
  else
    await new Promise<void>((resolve, reject) => {
      const enter = () => {
        signal.removeEventListener("abort", leave);
        resolve();
      };
      const leave = () => {
        shared.queue.splice(shared.queue.indexOf(enter), 1);
        reject(signal.reason);
      };
      shared.queue.push(enter);
      signal.addEventListener("abort", leave, { once: true });
    });
  return () => {
    const next = shared.queue.shift();
    if (next) next();
    else shared.free++;
  };
}
// Whether a folder has others inside that a rule could use.
const opens = (f: Folder) =>
  isFolderId(f.id) && (f.childFolderCount ?? 0) > 0 && f.isHidden !== true &&
  !isSearchFolder(f) && !(f.role && excluded.includes(f.role));

/**
 * One answer about what is inside `parent`, checked against the folders already
 * known. Undefined if the top level holds it. An answer that can't be right is
 * an error.
 */
export function nestedChild(
  raw: unknown,
  parent: Folder,
  known: ReadonlyMap<string, Folder>,
  root?: string,
): Folder | undefined {
  const child = raw as Folder | null;
  if (!child || !isFolderId(child.id) || child.id === root)
    throw new Error("Invalid folder");
  const same = known.get(child.id);
  // The top level already holds well-known and search folders, wherever
  // they are. Both answers must describe one folder. Any other repeat is
  // a cycle, a contradiction or a folder on the move.
  if (same && !same.listedIn && sameFolder(same, child) &&
      (isSearchFolder(child) || (same.role && child.parentFolderId === parent.id)))
    return;
  if (same || (!isSearchFolder(child) && child.parentFolderId !== parent.id))
    throw new Error("Inconsistent folder list");
  // No role: that comes only from Outlook's well-known names.
  return { ...child, role: undefined, listedIn: parent.id };
}

/**
 * Adds the folders inside the top-level ones. Graph lists one level at a time.
 * Excluded folders are never opened. If the mailbox has more folders than the
 * limits allow, only the top level comes back. A list shorter than its parent's
 * count is left out. An answer that contradicts itself is an error. `through`
 * limits the walk to these folders. After an error, a limit or `signal`, no
 * new request starts, and the walk ends once those on the way have answered.
 */
export async function withNested(
  graph: Graph,
  top: Folder[],
  through?: ReadonlySet<string>,
  signal?: AbortSignal,
): Promise<Folder[]> {
  const root = mailRoot(top);
  if (!root) return top;
  const all = [...top];
  const known = new Map(top.map((f) => [f.id, f]));
  const wanted = (f: Folder) => opens(f) && (!through || through.has(f.id));
  let requests = 0;
  let nested = 0;
  // Ends this walk from inside, at a limit or after an error.
  const halt = new Error("Folder walk ended");
  const ended = new AbortController();
  const live = AbortSignal.any(
    signal ? [signal, ended.signal] : [ended.signal],
  );
  const attempts: Attempts = {
    signal: live,
    before() {
      live.throwIfAborted();
      if (requests >= maxRequests) {
        ended.abort(halt);
        throw halt;
      }
      requests++;
    },
  };
  // Undefined once a limit is reached or another list has failed.
  const list = async (parent: Folder) => {
    const found: unknown[] = [];
    let cursor: Cursor | undefined;
    try {
      do {
        const leavePlace = await takePlace(graph, live);
        let page: Awaited<ReturnType<Graph["childFolders"]>>;
        try {
          page = await graph.childFolders(parent.id, cursor, attempts);
        } finally {
          leavePlace();
        }
        if (!Array.isArray(page.value)) throw new Error("Invalid folder list");
        found.push(...page.value);
        nested += page.value.length;
        if (nested > maxNested) {
          ended.abort(halt);
          return;
        }
        cursor = page.next;
      } while (cursor);
    } catch (error) {
      if (error === halt) return;
      ended.abort(halt);
      throw error;
    }
    return found;
  };
  let level = top.filter((f) => f.parentFolderId === root && wanted(f));
  for (let depth = 1; level.length && depth < maxDepth; depth++) {
    if (requests + level.length > maxRequests) return top;
    const next: Folder[] = [];
    for (let i = 0; i < level.length; i += atOnce) {
      const parents = level.slice(i, i + atOnce);
      const lists = (await Promise.allSettled(parents.map(list))).map((l) => {
        if (l.status === "rejected") throw l.reason;
        return l.value;
      });
      signal?.throwIfAborted();
      for (const [at, parent] of parents.entries()) {
        const found = lists[at];
        if (!found) return top;
        const short = found.length < parent.childFolderCount!;
        for (const child of found) {
          const folder = nestedChild(child, parent, known, root);
          if (!folder) continue;
          known.set(folder.id, folder);
          if (short) continue;
          all.push(folder);
          if (wanted(folder)) next.push(folder);
        }
      }
    }
    level = next;
  }
  return all;
}
/** Whether folders exist inside an offered one that the walk left out. */
export function hasUnlisted(folders: Folder[]) {
  const root = mailRoot(folders);
  const listed = new Set(folders.map((f) => f.listedIn));
  return !!root && folders.some((f) =>
    (f.listedIn || f.parentFolderId === root) && opens(f) && !listed.has(f.id));
}

// Names may hold characters that look like the sign between two folders. For
// comparison they all count as that sign, with or without spaces.
const signs =
  /(?:\s*[<>\u2039\u203a\u00ab\u00bb/\\|\u2190-\u21ff\u276c-\u2771\u2794-\u27be\u27e8-\u27eb\u3008-\u300b])+\s*/gu;
const pathKey = (names: string[]) =>
  names.map(nameKey).join("\u203a").replace(signs, "\u203a");

// Count the entire listing, including folders that can't be move targets.
// Names must differ beside each other, and whole paths everywhere.
export function distinctFolders(folders: Folder[]) {
  const ids = new Map<string, number>();
  const names = new Map<string, number>();
  const paths = new Map<string, Set<string>>();
  const line = lineage(folders);
  const beside = (f: Folder) => (f.listedIn ?? "") + "\n" + nameKey(f.displayName);
  const path = (f: Folder) => pathKey(line(f).map((p) => p.displayName));
  for (const f of folders) {
    ids.set(f.id, (ids.get(f.id) ?? 0) + 1);
    names.set(beside(f), (names.get(beside(f)) ?? 0) + 1);
    const key = path(f);
    paths.set(key, (paths.get(key) ?? new Set<string>()).add(f.listedIn ?? ""));
  }
  const clear = new Set(folders.filter((f) =>
    isFolderId(f.id) && ids.get(f.id) === 1 &&
      text(f.displayName) && !/[\u0080-\u009f\u2800]/.test(f.displayName) &&
      /[^\p{M}\s]/u.test(nameKey(f.displayName)) &&
      names.get(beside(f)) === 1 && paths.get(path(f))?.size === 1));
  // A folder is only as clear as every folder above it.
  return folders.filter((f) => {
    const above = line(f);
    return !!above.length && above.every((p) => clear.has(p));
  });
}

/**
 * Distinct folders with an ordinary place in the mailbox: top-level, or nested
 * only in folders that are themselves ordinary, visible and distinct.
 */
export function placedFolders(folders: Folder[]) {
  const root = mailRoot(folders);
  if (!root) return [];
  const line = lineage(folders);
  return distinctFolders(folders).filter((f) => {
    const above = line(f);
    return above[0].parentFolderId === root && above.every((p) =>
      p.id !== root && normalFolder(p) &&
      // Deleted folders keep their ID but sit inside Deleted Items.
      (!p.role || p.role === "inbox" || p.role === "archive") &&
      (p.listedIn === undefined || p.listedIn === p.parentFolderId));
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
  const direction = lang === "ar" ? "rtl" : "ltr";
  const marks = [r.standardFolder, r.customFolder].map((s) => nameKey(s.replace("{0}", "")));
  const reserved = new Set(placeholders.map(nameKey));
  const top = all.filter((f) => !f.listedIn);
  const standard = new Set(top.filter((f) => f.role).map((f) => nameKey(folderName(f))));
  const custom = new Set(top.filter((f) => !f.role).map((f) => nameKey(folderName(f))));
  const line = lineage(all);
  // A translated folder name can make a path look like a top-level folder.
  const nested = new Set(resolved.filter((f) => f.listedIn)
    .map((f) => pathKey(line(f).map(folderName))));
  const edge = direction === "rtl" ? "\u200f" : "\u200e";
  // Hold numbers left to right so separate digits can't meet across a word.
  // Brackets follow the page direction so "(Work) Old" and "Old (Work)"
  // stay distinct. Checks and exports keep the raw Outlook name.
  const show = (f: Folder) => folderName(f)
    .replace(/[\u061c\u200e\u200f]/g, "")
    .replace(/\p{N}[\p{N}\p{M}]*/gu, "\u200e$&\u200e")
    .replace(/[\p{Ps}\p{Pe}]\p{M}*/gu, edge + "$&" + edge)
    // A single one of these only ever stands between two folders.
    .replace(/[\u2039\u203a]/g, "$&$&");
  const showTop = (f: Folder) => {
    const name = show(f);
    const key = nameKey(name);
    const mark = reserved.has(key) || marks.some((suffix) => key.endsWith(suffix)) ||
      (f.role ? custom : standard).has(key) || nested.has(pathKey([folderName(f)]));
    const template = f.role ? r.standardFolder : r.customFolder;
    return mark ? template.replace("{0}", () => name) : name;
  };
  // The sign mirrors in Arabic. The marks keep each folder on its own side of
  // it, so a path always reads from the top-level folder in page direction.
  return new Map(resolved.map((f) => {
    const [first, ...rest] = line(f);
    return [f.id, [showTop(first), ...rest.map(show)]
      .join(edge + " \u203a " + edge)] as const;
  }));
}
