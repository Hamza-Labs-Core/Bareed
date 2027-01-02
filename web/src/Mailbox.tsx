import {
  Fragment,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { AccountInfo } from "@azure/msal-browser";
import {
  ListFilter,
  LogOut,
  Menu,
  Paperclip,
  RefreshCw,
  Search,
  SquarePen,
  X,
} from "lucide-react";
import { mailbox, type Client } from "./auth";
import {
  normalizeSearch,
  type Cursor,
  type Draft,
  type Folder,
  type Message,
} from "./graph";
import { FolderList } from "./FolderList";
import { useFolderTree } from "./folderTree";
import { Composer, recover } from "./Composer";
import { ServerRules } from "./ServerRules";
import { finishAbandonedConsent } from "./ruleAuth";
import { Reader, sender, addresses, Failure } from "./Reader";
import { Rules } from "./FolderRules";
import { hasRules, rulesKey } from "./rule-engine";
import { ruleLabels } from "./rules-labels";
import type { Labels } from "./labels";

interface Props {
  account: AccountInfo;
  client: Client;
  t: Labels;
  lang: string;
  toggle: ReactNode;
  login: () => void;
  logo: string;
}
export function Mailbox({
  account,
  client,
  t,
  lang,
  toggle,
  login,
  logo,
}: Props) {
  // MSAL describes the same account with a new object each time it is asked. A
  // new language, for one, must not load the mailbox again.
  const graph = useMemo(
    () => mailbox(client, account),
    [client, account.homeAccountId],
  );
  const key = "bareed.draft.v1." + account.homeAccountId;
  const [draft, setDraft] = useState(() => recover(key));
  const [initialDraft, setInitialDraft] = useState<Draft>();
  const [stored, setStored] = useState(true);
  const [open, setOpen] = useState(false);
  const rules = rulesKey(account.homeAccountId);
  const ruleText = lang === "ar" ? ruleLabels.ar : ruleLabels.en;
  const [rulesOpen, setRulesOpen] = useState<{ source?: Message }>();
  const [busy, setBusy] = useState(false);
  const [drawer, setDrawer] = useState(false);
  const [toast, setToast] = useState<keyof Labels>();
  const [folders, setFolders] = useState<Folder[]>([]);
  const [folderError, setFolderError] = useState<unknown>();
  const [folder, setFolder] = useState("inbox");
  const [input, setInput] = useState("");
  const [search, setSearch] = useState("");
  const [version, refresh] = useState(0);
  const [id, select] = useState("");
  const [rows, setRows] = useState<Message[]>([]);
  const [next, setNext] = useState<Cursor>();
  const [cursor, setCursor] = useState<Cursor>();
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<unknown>();
  const [retry, setRetry] = useState(0);
  const folderName = (item: Folder) =>
    item.role ? t[item.role] : item.displayName;
  // The chosen folder keeps its name while Bareed looks for its place.
  const [picked, setPicked] = useState<Folder>();
  const chosen = picked?.id === folder ? picked : undefined;
  const {
    tree,
    dispatch,
    path: found,
    gone,
  } = useFolderTree(graph, folders, folder, !!chosen);
  const path = found.length ? found : chosen ? [chosen] : [];
  const current = path.at(-1);
  const sentFolderId = folders.find((f) => f.role === "sentitems")?.id;
  const name = account.name || account.username;
  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(undefined), 5000);
    return () => clearTimeout(timer);
  }, [toast]);
  // Counts the lists asked for or taken over, so only the newest one is kept.
  const listing = useRef(0);
  useEffect(() => {
    const mine = ++listing.current;
    setFolderError(undefined);
    graph
      .folders()
      .then((items) => {
        if (mine === listing.current) setFolders(items);
      })
      .catch((e) => {
        if (mine === listing.current) setFolderError(e);
      });
    return () => {
      listing.current++;
    };
  }, [graph, version]);
  // Rules just read these. A refresh that began earlier must not replace them.
  function adoptFolders(items: Folder[]) {
    listing.current++;
    setFolderError(undefined);
    setFolders(items);
  }
  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(undefined);
    if (!cursor) setRows([]);
    graph
      .messages(folder, search, cursor)
      .then((page) => {
        if (!active) return;
        setRows((old) =>
          cursor
            ? old.concat(
                page.value.filter((m) => !old.some((o) => o.id === m.id)),
              )
            : page.value,
        );
        setNext(page.next);
      })
      .catch((e) => {
        if (active) setError(e);
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [graph, folder, search, version, cursor, retry]);
  function navigate(target: string, query = "") {
    setDrawer(false);
    select("");
    setCursor(undefined);
    setFolder(target);
    setSearch(query);
    setInput(query);
    if (target === folder && query === search) refresh((n) => n + 1);
  }
  // Outlook no longer has the chosen folder. Search results can stay.
  useEffect(() => {
    if (!gone) return;
    setPicked(undefined);
    if (search) setFolder("inbox");
    else navigate("inbox");
  }, [gone]);
  function save(value: Draft | null) {
    setDraft(value);
    try {
      if (value) sessionStorage.setItem(key, JSON.stringify(value));
      else sessionStorage.removeItem(key);
      setStored(true);
      return true;
    } catch {
      setStored(false);
      return false;
    }
  }
  function compose(source?: Message) {
    if (busy) return;
    setDrawer(false);
    if (draft && source?.id !== draft.replyId) {
      setToast("conflict");
      return;
    }
    if (!draft) {
      // Prefilled Reply-To and subject alone are not user edits.
      const initial = {
        to: source
          ? addresses(
              source.replyTo?.length
                ? source.replyTo
                : source.from
                  ? [source.from]
                  : [],
            )
          : "",
        cc: "",
        bcc: "",
        subject: source
          ? "Re: " + (source.subject ?? "").replace(/^(?:\s*re\s*:\s*)+/i, "")
          : "",
        body: "",
        files: [],
        replyId: source?.id,
      };
      setInitialDraft(initial);
      setDraft(initial);
    }
    setOpen(true);
  }
  async function signOut() {
    const losses = [
      draft && t.confirmExit,
      hasRules(rules) && ruleText.confirmExit,
    ].filter(Boolean);
    if (busy || (losses.length && !confirm(losses.join("\n\n")))) return;
    setBusy(true);
    try {
      await finishAbandonedConsent(client);
      sessionStorage.removeItem(key);
      sessionStorage.removeItem(rules);
      await client.clearCache({ account });
      location.replace("/");
    } catch {
      setBusy(false);
      setToast("signOutError");
    }
  }
  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="topbar-start">
          <button
            className="menu-btn"
            aria-label={t.menu}
            onClick={() => setDrawer(true)}
          >
            <Menu size={18} />
          </button>
          <div className="brand">
            <img className="brand-logo" src={logo} alt="" />
            <div className="brand-name">
              <span>{t.brand}</span>
            </div>
          </div>
        </div>
        <form
          className="search-wrap"
          onSubmit={(e) => {
            e.preventDefault();
            navigate(folder, normalizeSearch(input));
          }}
        >
          <Search className="search-icon" />
          <input
            className="search-input"
            type="search"
            aria-label={t.search}
            placeholder={t.search}
            autoComplete="off"
            maxLength={256}
            value={input}
            onChange={(e) => setInput(e.target.value)}
          />
          {(input || search) && (
            <button
              type="button"
              className="search-clear visible"
              aria-label={t.clear}
              onClick={() => navigate(folder)}
            >
              <X size={14} />
            </button>
          )}
        </form>
        <div className="topbar-end">
          {toggle}
          <button
            className="top-chip"
            disabled={busy}
            aria-label={t.signOut}
            onClick={signOut}
          >
            <LogOut />
            <span>{t.signOut}</span>
          </button>
        </div>
      </header>
      {drawer && (
        <div
          className="drawer-backdrop open"
          onClick={() => setDrawer(false)}
        />
      )}
      <main className="workspace">
        <aside className={"rail" + (drawer ? " open" : "")}>
          <button
            className="compose-btn"
            disabled={busy}
            onClick={() => compose()}
          >
            <SquarePen />
            {t.compose}
          </button>
          {/* Recovery must stay in place while the mailbox folders load. */}
          {draft && !open && (
            <div className="draft-recovery visible">
              <div className="draft-recovery-title">
                <span className="draft-recovery-dot" />
                {draft.pending ? t.check : t.saved}
              </div>
              <div className="draft-recovery-sub" dir="auto">
                {draft.subject || t.noSubject}
              </div>
              <button
                className="draft-recovery-btn"
                onClick={() => {
                  setDrawer(false);
                  setOpen(true);
                }}
              >
                {t.recover}
              </button>
            </div>
          )}
          <FolderList
            {...{ folders, tree, dispatch, t, folderName, login }}
            rtl={lang === "ar"}
            current={search ? undefined : current?.id}
            select={(item) => {
              setPicked(item);
              navigate(item.role ?? item.id);
            }}
          />
          <button
            className="folder-item"
            disabled={busy}
            onClick={() => {
              setDrawer(false);
              setRulesOpen({});
            }}
          >
            <span className="folder-label">
              <ListFilter className="folder-icon" />
              {ruleText.rules}
            </span>
          </button>
          {!!folderError && (
            <Failure
              error={folderError}
              t={t}
              login={login}
              retry={() => refresh((n) => n + 1)}
            />
          )}
          <ServerRules
            {...{ client, account, lang, graph }}
            disabled={busy || open}
          />
          <div className="rail-footer">
            <div className="user-avatar">{name[0]}</div>
            <div className="user-meta">
              <bdi className="user-name">{name}</bdi>
              <bdi className="user-email">{account.username}</bdi>
            </div>
          </div>
        </aside>
        <section className="list-pane">
          <div className="list-header">
            <h1 className="list-title">
              {search
                ? t.results
                : !current
                  ? t.inbox
                  : path.map((item, i) => (
                      <Fragment key={item.id}>
                        {i > 0 && " › "}
                        <bdi>{folderName(item)}</bdi>
                      </Fragment>
                    ))}
            </h1>
            <span className="list-count">{rows.length}</span>
            <button
              className="icon-btn"
              aria-label={t.refresh}
              onClick={() => navigate(folder, search)}
            >
              <RefreshCw size={16} />
            </button>
          </div>
          <ul className="message-list">
            {rows.map((m) => (
              <li key={m.id}>
                <button
                  className={
                    "message-row" +
                    (id === m.id ? " active" : "") +
                    (m.isRead ? "" : " unread")
                  }
                  onClick={() => select(m.id)}
                >
                  <div className="row-top">
                    <span className="row-sender">
                      {!m.isRead && <span className="unread-dot" />}
                      <bdi className="row-sender-text">
                        {m.isDraft ||
                        (search
                          ? sentFolderId && m.parentFolderId === sentFolderId
                          : folder === "sentitems" ||
                            path[0]?.role === "sentitems")
                          ? addresses(m.toRecipients) || t.noSubject
                          : sender(m)}
                      </bdi>
                    </span>
                    <span className="row-time">
                      {m.receivedDateTime &&
                        new Date(m.receivedDateTime).toLocaleDateString(lang, {
                          month: "short",
                          day: "numeric",
                        })}
                    </span>
                  </div>
                  <div className="row-subject">
                    <span dir="auto">{m.subject || t.noSubject}</span>
                    {m.hasAttachments && <Paperclip className="attach-mini" />}
                  </div>
                  <div className="row-snippet" dir="auto">
                    {m.bodyPreview}
                  </div>
                </button>
              </li>
            ))}
            {loading ? (
              <li className="empty-state">{t.loading}</li>
            ) : error ? (
              <li>
                <Failure
                  {...{ error, t, login }}
                  retry={() => setRetry((n) => n + 1)}
                />
              </li>
            ) : next ? (
              <li className="empty-state">
                <button className="top-chip" onClick={() => setCursor(next)}>
                  {t.more}
                </button>
              </li>
            ) : !rows.length ? (
              <li className="empty-state">{t.empty}</li>
            ) : null}
          </ul>
        </section>
        {id ? (
          <Reader
            key={id}
            {...{ id, t, graph, lang, login }}
            back={() => select("")}
            reply={compose}
            createRule={(source) => {
              if (!busy) setRulesOpen({ source });
            }}
            createRuleLabel={ruleText.create}
          />
        ) : (
          <section className="reading-pane">
            <p className="empty-state">{t.select}</p>
          </section>
        )}
      </main>
      {open && draft && (
        <Composer
          {...{ graph, t, draft, stored, busy, setBusy, save, login }}
          pristine={draft === initialDraft}
          close={() => {
            if (draft === initialDraft) setDraft(null);
            setInitialDraft(undefined);
            setOpen(false);
          }}
          sent={() => {
            setOpen(false);
            setToast("sent");
            navigate("sentitems");
            refresh((n) => n + 1);
          }}
        />
      )}
      {rulesOpen && (
        <Rules
          {...{ graph, t, lang, login, folders, folderName }}
          {...{ setBusy, folderError }}
          setFolders={adoptFolders}
          r={ruleText}
          storageKey={rules}
          lockName={"bareed.rules." + account.homeAccountId}
          current={current?.id}
          source={rulesOpen.source}
          close={() => setRulesOpen(undefined)}
          refresh={() => navigate(folder, search)}
        />
      )}
      {toast && (
        <div role="status" className="toast show">
          {t[toast]}
        </div>
      )}
    </div>
  );
}
