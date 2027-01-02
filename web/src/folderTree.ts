import { useEffect, useReducer, useRef } from "react";
import type { Cursor, Folder, Graph } from "./graph";
import { isSearchFolder, lineage, nestedChild } from "./ruleFolders";

// The sidebar's folders. Anything Outlook lists can be browsed. What rules may
// use is decided separately, in ruleFolders.ts.
interface Branch {
  items: Folder[];
  // Stale means wanted again. The old items stay until the new ones are here.
  status: "stale" | "loading" | "ready" | "error";
  from?: Cursor;
  next?: Cursor;
  request?: number;
  error?: unknown;
}
export interface Tree {
  open: ReadonlySet<string>;
  branches: ReadonlyMap<string, Branch>;
}
type Loaded = { value: unknown[]; next?: Cursor };
type Action =
  | { kind: "refresh" }
  | { kind: "toggle"; id: string }
  | { kind: "more"; id: string }
  | { kind: "retry"; id: string }
  | { kind: "start"; id: string; request: number }
  | { kind: "loaded"; id: string; request: number; page: Loaded; top: Folder[] }
  | { kind: "failed"; id: string; request: number; error: unknown };

const empty: Tree = { open: new Set(), branches: new Map() };
// As in the rules, below the four requests Outlook allows at once.
const atOnce = 3;

export const canOpen = (f: Folder) =>
  (f.childFolderCount ?? 0) > 0 && !isSearchFolder(f);
const everyFolder = (top: Folder[], tree: Tree) =>
  top.concat(...[...tree.branches.values()].map((b) => b.items));

function accept(tree: Tree, branch: Branch, action: Action & { kind: "loaded" }) {
  const { id, page, top } = action;
  const all = everyFolder(top, tree);
  const parent = all.find((f) => f.id === id);
  const above = parent ? lineage(all)(parent) : [];
  const branches = new Map(tree.branches);
  if (!parent || !above.length) {
    // A refresh took the folder away while its contents were on the way.
    branches.delete(id);
    return { ...tree, branches };
  }
  const items = branch.from ? [...branch.items] : [];
  try {
    if (!Array.isArray(page.value)) throw new Error("Invalid folder list");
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
    branches.set(id, { items: branch.items, status: "error", error });
    return { ...tree, branches };
  }
  // A folder is in one place. The latest answer says where.
  const here = new Set(items.map((f) => f.id));
  for (const [other, b] of branches)
    if (other !== id && b.items.some((f) => here.has(f.id)))
      branches.set(other, { ...b, items: b.items.filter((f) => !here.has(f.id)) });
  branches.set(id, { items, status: "ready", next: page.next });
  return { ...tree, branches };
}

function reduce(tree: Tree, action: Action): Tree {
  const branches = new Map(tree.branches);
  if (action.kind === "refresh") {
    if (!branches.size) return tree;
    for (const [id, { items }] of branches)
      branches.set(id, { items, status: "stale" });
    return { ...tree, branches };
  }
  const { id } = action;
  const branch = branches.get(id);
  if (action.kind === "toggle") {
    const open = new Set(tree.open);
    if (!open.delete(id)) open.add(id);
    return { ...tree, open };
  }
  if (action.kind === "start") {
    branches.set(id, {
      items: [],
      ...branch,
      status: "loading",
      error: undefined,
      request: action.request,
    });
    return { ...tree, branches };
  }
  if (!branch) return tree;
  if (action.kind === "more" || action.kind === "retry") {
    if (branch.status === "loading") return tree;
    const from = action.kind === "more" ? branch.next : branch.from;
    branches.set(id, { items: branch.items, status: "stale", from });
    return { ...tree, branches };
  }
  // An answer to a request that a refresh or retry has replaced.
  if (branch.request !== action.request) return tree;
  if (action.kind === "loaded") return accept(tree, branch, action);
  branches.set(id, {
    items: branch.items,
    from: branch.from,
    status: "error",
    error: action.error,
  });
  return { ...tree, branches };
}

/** Lists what is inside a folder only once it is open on screen. */
export function useFolderTree(graph: Graph, top: Folder[]) {
  const [tree, dispatch] = useReducer(reduce, empty);
  const requests = useRef(0);
  useEffect(() => dispatch({ kind: "refresh" }), [top]);
  useEffect(() => {
    let room = atOnce;
    for (const b of tree.branches.values()) if (b.status === "loading") room--;
    const visit = (folders: Folder[]) => {
      for (const f of folders) {
        if (!tree.open.has(f.id) || !canOpen(f)) continue;
        const branch = tree.branches.get(f.id);
        if ((!branch || branch.status === "stale") && room > 0) {
          room--;
          const { id } = f;
          const request = ++requests.current;
          dispatch({ kind: "start", id, request });
          graph.childFolders(id, branch?.from).then(
            (page) => dispatch({ kind: "loaded", id, request, page, top }),
            (error) => dispatch({ kind: "failed", id, request, error }),
          );
        }
        if (branch) visit(branch.items);
      }
    };
    visit(top);
  }, [graph, top, tree]);
  /** From the top level down to a folder, or empty if it isn't loaded. */
  const pathTo = (wanted: string) => {
    const all = everyFolder(top, tree);
    const folder = all.find((f) => f.id === wanted || f.role === wanted);
    return folder ? lineage(all)(folder) : [];
  };
  return { tree, dispatch, pathTo };
}
export type TreeDispatch = ReturnType<typeof useFolderTree>["dispatch"];
