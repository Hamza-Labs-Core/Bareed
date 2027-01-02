import { useId, type KeyboardEvent } from "react";
import {
  Archive,
  ChevronDown,
  ChevronUp,
  FilePenLine,
  Folder as FolderIcon,
  Inbox,
  Send,
  ShieldAlert,
  Trash2,
  Upload,
} from "lucide-react";
import type { Folder } from "./graph";
import { canOpen, type Tree, type TreeDispatch } from "./folderTree";
import type { Labels } from "./labels";
import { Failure } from "./Reader";

const icons = {
  inbox: Inbox,
  sentitems: Send,
  drafts: FilePenLine,
  archive: Archive,
  deleteditems: Trash2,
  junkemail: ShieldAlert,
  outbox: Upload,
};
interface Props {
  tree: Tree;
  dispatch: TreeDispatch;
  t: Labels;
  rtl: boolean;
  current?: string;
  folderName: (folder: Folder) => string;
  select: (folder: Folder) => void;
  login: () => void;
}

const row = (li: Element | null | undefined) =>
  li?.querySelector<HTMLElement>(":scope > .folder-row > .folder-item");
/**
 * Arrow keys beside the normal Tab order. The one that points into the list
 * opens a folder, then goes in. The other closes it, then goes out.
 */
function move(e: KeyboardEvent<HTMLElement>, rtl: boolean, isOpen?: boolean) {
  if (e.ctrlKey || e.altKey || e.metaKey || e.shiftKey) return;
  const li = e.currentTarget.closest("li")!;
  const inward = e.key === (rtl ? "ArrowLeft" : "ArrowRight");
  const outward = e.key === (rtl ? "ArrowRight" : "ArrowLeft");
  let target: HTMLElement | null | undefined;
  if (inward || outward) {
    e.preventDefault();
    if (isOpen === !inward && isOpen !== undefined) return true;
    target = inward
      ? row(li.querySelector(":scope > .folder-children > ul > li"))
      : row(li.parentElement?.closest("li"));
  } else if (["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) {
    e.preventDefault();
    const all = [
      ...li
        .closest(".folder-list")!
        .querySelectorAll<HTMLElement>(".folder-row > .folder-item"),
    ];
    const at = all.indexOf(row(li)!);
    target =
      e.key === "Home"
        ? all[0]
        : e.key === "End"
          ? all.at(-1)
          : all[at + (e.key === "ArrowDown" ? 1 : -1)];
  }
  target?.focus();
}

export function FolderList({ folders, ...props }: Props & { folders: Folder[] }) {
  return (
    <ul className="folder-list">
      {folders.map((folder) => (
        <FolderRow key={folder.id} {...props} folder={folder} above={[]} />
      ))}
    </ul>
  );
}
function FolderRow({
  folder,
  above,
  ...props
}: Props & { folder: Folder; above: string[] }) {
  const { tree, dispatch, t, rtl, current, folderName, select, login } = props;
  const inside = useId();
  const { id } = folder;
  const Icon = folder.role ? icons[folder.role] : FolderIcon;
  const name = folderName(folder);
  const active = id === current;
  const isOpen = canOpen(folder) ? tree.open.has(id) : undefined;
  const branch = tree.branches.get(id);
  // A folder can't hold itself. Never draw one below its own row.
  const line = [...above, id];
  const items = branch?.items.filter((f) => !line.includes(f.id)) ?? [];
  const label = t.foldersIn.replace("{0}", () => name);
  const toggle = () => dispatch({ kind: "toggle", id });
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (move(e, rtl, isOpen)) toggle();
  };
  return (
    <li>
      <div className="folder-row">
        <button
          className={"folder-item" + (active ? " active" : "")}
          aria-current={active}
          onClick={() => select(folder)}
          onKeyDown={onKeyDown}
        >
          <span className="folder-label">
            <Icon className="folder-icon" />
            <bdi>{name}</bdi>
          </span>
          {!!folder.unreadItemCount && (
            <span className="folder-count">{folder.unreadItemCount}</span>
          )}
        </button>
        {isOpen !== undefined && (
          <button
            className="folder-toggle"
            aria-label={label}
            title={label}
            aria-expanded={isOpen}
            aria-controls={isOpen ? inside : undefined}
            onClick={toggle}
            onKeyDown={onKeyDown}
          >
            {isOpen ? <ChevronUp size={16} /> : <ChevronDown size={16} />}
          </button>
        )}
      </div>
      {isOpen && (
        <div className="folder-children" id={inside}>
          {!!items.length && (
            <ul aria-label={label}>
              {items.map((child) => (
                <FolderRow
                  key={child.id}
                  {...props}
                  folder={child}
                  above={line}
                />
              ))}
            </ul>
          )}
          {branch?.status === "error" ? (
            <Failure
              error={branch.error}
              t={t}
              login={login}
              retry={() => dispatch({ kind: "retry", id })}
            />
          ) : branch?.status !== "ready" ? (
            <p role="status" className="folder-note">
              {t.loading}
            </p>
          ) : branch.next ? (
            <button
              className="top-chip"
              onClick={() => dispatch({ kind: "more", id })}
            >
              {t.moreFolders}
            </button>
          ) : (
            !items.length && (
              <p className="folder-note">{t.noFolders}</p>
            )
          )}
        </div>
      )}
    </li>
  );
}
