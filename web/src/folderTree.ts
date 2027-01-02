import { useEffect, useMemo, useReducer, useRef, useState } from "react";
import {
  GraphError,
  isFolderId,
  type Cursor,
  type Folder,
  type Graph,
} from "./graph";
import { isSearchFolder, lineage, nestedChild } from "./ruleFolders";

// The sidebar's folders. Anything Outlook lists can be browsed. What rules may
// use is decided separately, in ruleFolders.ts.
interface Branch {
  // What is on screen, and how many pages it took.
  items: Folder[];
  pages: number;
  // Stale means wanted again. The old items stay until the new ones are here.
  status: "stale" | "loading" | "ready" | "error";
  // The page to ask for, or the first one.
  from?: Cursor;
  next?: Cursor;
  request?: number;
  error?: unknown;
  // While replacing what is on screen: the pages wanted, and those read so far.
  reload?: number;
  fresh?: { items: Folder[]; pages: number };
}
export interface Tree {
  open: ReadonlySet<string>;
  branches: ReadonlyMap<string, Branch>;
  // The top-level list that the last refresh was for.
  top?: Folder[];
}
type Loaded = { value: unknown[]; next?: Cursor };
type Action =
  | { kind: "refresh"; top: Folder[] }
  | { kind: "toggle"; id: string }
  | { kind: "more"; id: string }
  | { kind: "retry"; id: string }
  | { kind: "start"; id: string; request: number; from?: Cursor }
  | {
      kind: "loaded";
      id: string;
      request: number;
      page: Loaded;
      top: Folder[];
      // Folders to look for past the pages that were on screen.
      keep: ReadonlySet<string>;
    }
  | { kind: "failed"; id: string; request: number; error: unknown };

const empty: Tree = { open: new Set(), branches: new Map() };
// As in the rules, below the four requests Outlook allows at once.
const atOnce = 3;
// The most pages a refresh reads again inside one folder.
const maxReload = 10;
// The most folders read one by one to find where the chosen one is.
const maxAbove = 10;

export const canOpen = (f: Folder) =>
  (f.childFolderCount ?? 0) > 0 && !isSearchFolder(f);
const everyFolder = (top: Folder[], tree: Tree) =>
  top.concat(...[...tree.branches.values()].map((b) => b.items));

/** Drops folders from every branch but one. A folder is only in one place. */
function without(
  branches: ReadonlyMap<string, Branch>,
  ids: ReadonlySet<string>,
  except?: string,
) {
  const left = new Map(branches);
  for (const [id, b] of branches)
    if (id !== except && b.items.some((f) => ids.has(f.id)))
      left.set(id, { ...b, items: b.items.filter((f) => !ids.has(f.id)) });
  return left;
}
/**
 * A folder that is now top-level leaves the folder it was in before. One that
 * no longer holds others loses the list it had, and with it every path there.
 */
function settle(old: Tree, top: Folder[]): Tree {
  const ids = new Set(top.map((f) => f.id));
  const tree = everyFolder([], old).some((f) => ids.has(f.id))
    ? { ...old, branches: without(old.branches, ids) }
    : old;
  const leaves = everyFolder(top, tree).filter(
    (f) => !canOpen(f) && tree.branches.has(f.id),
  );
  if (!leaves.length) return tree;
  const branches = new Map(tree.branches);
  for (const f of leaves) branches.delete(f.id);
  return { ...tree, branches };
}
/** Visits each open folder on screen once. `visit` says whether to go in. */
function walk(
  top: Folder[],
  tree: Tree,
  visit: (folder: Folder, branch?: Branch) => boolean,
) {
  const seen = new Set<string>();
  const into = (folders: Folder[]) => {
    for (const f of folders) {
      if (!tree.open.has(f.id) || !canOpen(f) || seen.has(f.id)) continue;
      seen.add(f.id);
      const branch = tree.branches.get(f.id);
      if (visit(f, branch) && branch) into(branch.items);
    }
  };
  into(top);
}

function accept(old: Tree, action: Action & { kind: "loaded" }): Tree {
  const { id, page, top, keep } = action;
  const tree = settle(old, top);
  const branch = tree.branches.get(id);
  if (!branch) return tree;
  const { reload } = branch;
  const all = everyFolder(top, tree);
  const parent = all.find((f) => f.id === id);
  const above = parent ? lineage(all)(parent) : [];
  const branches = new Map(tree.branches);
  if (!parent || !above.length) {
    // The folder itself went away while its contents were on the way.
    branches.delete(id);
    return { ...tree, branches };
  }
  const before =
    reload !== undefined ? branch.fresh : branch.from ? branch : undefined;
  const items = [...(before?.items ?? [])];
  const pages = (before?.pages ?? 0) + 1;
  try {
    if (!Array.isArray(page.value)) throw new Error("Invalid folder list");
    // Earlier pages can list a folder that has become a parent of this one.
    if (items.some((f) => above.some((p) => p.id === f.id)))
      throw new Error("Inconsistent folder list");
    const known = new Map([...top, ...above, ...items].map((f) => [f.id, f]));
    const root = top.find((f) => f.role === "inbox")?.parentFolderId;
    for (const raw of page.value) {
      const child = nestedChild(raw, parent, known, root);
      if (!child) continue;
      known.set(child.id, child);
      if (child.isHidden !== true) items.push(child);
    }
  } catch (error) {
    // Pages that don't fit together are read again from the first one.
    branches.set(id, {
      items: branch.items,
      pages: branch.pages,
      status: "error",
      error,
      reload: reload ?? Math.max(1, branch.pages),
    });
    return { ...tree, branches };
  }
  const here = new Set(items.map((f) => f.id));
  const lost = branch.items.some((f) => keep.has(f.id) && !here.has(f.id));
  if (
    reload !== undefined &&
    page.next &&
    pages < maxReload &&
    (pages < reload || lost)
  ) {
    branches.set(id, {
      items: branch.items,
      pages: branch.pages,
      status: "stale",
      reload,
      fresh: { items, pages },
      from: page.next,
    });
    return { ...tree, branches };
  }
  branches.set(id, { items, pages, status: "ready", next: page.next });
  // The latest answer says where a folder is.
  return { ...tree, branches: without(branches, here, id) };
}

function reduce(tree: Tree, action: Action): Tree {
  if (action.kind === "refresh") {
    const { top } = action;
    if (!tree.branches.size) return { ...tree, top };
    // What is closed is read again only when it is opened.
    const branches = new Map<string, Branch>();
    const settled = settle(tree, action.top);
    walk(action.top, settled, (f, b) => {
      if (b)
        branches.set(f.id, {
          items: b.items,
          pages: b.pages,
          status: "stale",
          reload: Math.min(maxReload, Math.max(1, b.pages)),
        });
      return true;
    });
    return { ...tree, branches, top };
  }
  const { id } = action;
  const branch = tree.branches.get(id);
  const put = (b: Branch): Tree => ({
    ...tree,
    branches: new Map(tree.branches).set(id, b),
  });
  if (action.kind === "toggle") {
    const open = new Set(tree.open);
    if (!open.delete(id)) open.add(id);
    return { ...tree, open };
  }
  if (action.kind === "start") {
    // A refresh came first, and this request asks for a page from before it.
    if (branch && (branch.status !== "stale" || branch.from !== action.from))
      return tree;
    return put({
      ...(branch ?? { items: [], pages: 0 }),
      status: "loading",
      error: undefined,
      request: action.request,
    });
  }
  if (!branch) return tree;
  const { items, pages, reload, from } = branch;
  if (action.kind === "more")
    return branch.status === "ready" && branch.next
      ? put({ items, pages, status: "stale", from: branch.next })
      : tree;
  if (action.kind === "retry")
    return branch.status === "error"
      ? put({ items, pages, status: "stale", reload, from })
      : tree;
  // An answer to a request that a refresh or retry has replaced.
  if (branch.request !== action.request) return tree;
  if (action.kind === "loaded") return accept(tree, action);
  return put({
    items,
    pages,
    status: "error",
    error: action.error,
    reload,
    // A reload starts over. Otherwise only this page is missing.
    from: reload === undefined ? from : undefined,
  });
}

/**
 * Where a folder is now, read upwards from its ID, for when no open list shows
 * it. Null if Outlook no longer has it.
 */
async function locate(graph: Graph, top: Folder[], id: string) {
  const root = top.find((f) => f.role === "inbox")?.parentFolderId;
  const line: Folder[] = [];
  let at = id;
  while (line.length < maxAbove) {
    let raw: unknown;
    try {
      raw = await graph.folder(at);
    } catch (error) {
      if (at === id && error instanceof GraphError && error.status === 404)
        return null;
      throw error;
    }
    const f = raw as Folder | null;
    if (
      f?.id !== at ||
      typeof f.displayName !== "string" ||
      !isFolderId(f.parentFolderId)
    )
      throw new Error("Invalid folder");
    line.unshift({ ...f, role: undefined });
    at = f.parentFolderId;
    if (at === root) return line;
    const parent = top.find((p) => p.id === at);
    if (parent) return [parent, ...line];
    if (line.some((p) => p.id === at)) break;
  }
  throw new Error("Folder out of reach");
}

/**
 * Lists what is inside a folder only once it is open on screen. `chosen` is the
 * ID or role on show. `follow` keeps an ID's path true after a refresh.
 */
export function useFolderTree(
  graph: Graph,
  top: Folder[],
  chosen: string,
  follow: boolean,
) {
  const [raw, dispatch] = useReducer(reduce, empty);
  const tree = useMemo(() => settle(raw, top), [raw, top]);
  const requests = useRef(0);
  // Requests without an answer yet, also those a refresh has replaced. Each
  // answer, even one that changes nothing, lets the next request go.
  const waiting = useRef(0);
  const [answers, answered] = useReducer((n: number) => n + 1, 0);
  const [located, setLocated] = useState<{
    id: string;
    top: Folder[];
    line: Folder[] | null;
  }>();

  const { listed, settled } = useMemo(() => {
    const all = everyFolder(top, tree);
    const folder = all.find((f) => f.id === chosen || f.role === chosen);
    // With a new top-level list, the open folders are about to be read again.
    let settled = tree.top === top;
    walk(top, tree, (_, branch) => {
      if (branch?.status !== "ready" && branch?.status !== "error")
        settled = false;
      return true;
    });
    return { listed: folder ? lineage(all)(folder) : [], settled };
  }, [top, tree, chosen]);
  const answer =
    follow && located?.id === chosen && located.top === top
      ? located
      : undefined;
  // Until Outlook answers, the path stays as it last was.
  const last = useRef<{ chosen: string; path: Folder[] }>(undefined);
  const path = listed.length
    ? listed
    : answer
      ? (answer.line ?? [])
      : last.current?.chosen === chosen
        ? last.current.path
        : [];
  last.current = { chosen, path };

  useEffect(() => dispatch({ kind: "refresh", top }), [top]);
  useEffect(() => {
    const finish = (action: Action) => {
      waiting.current--;
      answered();
      dispatch(action);
    };
    walk(top, tree, ({ id }, branch) => {
      if (
        (!branch || branch.status === "stale") &&
        waiting.current < atOnce
      ) {
        waiting.current++;
        const request = ++requests.current;
        dispatch({ kind: "start", id, request, from: branch?.from });
        graph.childFolders(id, branch?.from).then(
          (page) =>
            finish({
              kind: "loaded",
              id,
              request,
              page,
              top,
              keep: new Set(last.current?.path.map((f) => f.id)),
            }),
          (error) => finish({ kind: "failed", id, request, error }),
        );
      }
      // Read a changed list before the ones inside it, which may have moved.
      return (
        branch?.reload === undefined ||
        branch.status === "ready" ||
        branch.status === "error"
      );
    });
  }, [graph, top, tree, answers]);

  const lost = follow && !!top.length && settled && !listed.length && !answer;
  useEffect(() => {
    if (!lost) return;
    let active = true;
    const found = (line: Folder[] | null) => {
      if (active) setLocated({ id: chosen, top, line });
    };
    // Without an answer the path is unknown, and the folder's name stands alone.
    locate(graph, top, chosen).then(found, () => found([]));
    return () => {
      active = false;
    };
  }, [graph, top, chosen, lost]);
  return {
    tree,
    dispatch,
    path,
    gone: !listed.length && answer?.line === null,
  };
}
export type TreeDispatch = ReturnType<typeof useFolderTree>["dispatch"];
