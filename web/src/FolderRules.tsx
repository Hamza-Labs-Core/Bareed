import { useEffect, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  Download,
  Pencil,
  Plus,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { GraphError, type Folder, type Graph, type Message } from "./graph";
import {
  folderLabels,
  hasUnlisted,
  sameListing,
  withNested,
} from "./ruleFolders";
import type { Labels } from "./labels";
import type { RuleLabels } from "./rules-labels";
import {
  exportRules,
  fields,
  importRules,
  loadRules,
  mayReplace,
  maxFile,
  maxName,
  maxValue,
  opsFor,
  previewRules,
  readRule,
  ruleFolders,
  RuleError,
  runRules,
  saveRules,
  type Condition,
  type Field,
  type Op,
  type Outcome,
  type Preview,
  type Rule,
  type Stop,
} from "./rule-engine";

const blank: Condition = { field: "sender", op: "equals", value: "" };
const outcomeOrder: Outcome[] = [
  "applied",
  "skipped",
  "refused",
  "partial",
  "uncertain",
  "uncertainMove",
  "notAttempted",
];

interface ConditionsProps {
  r: RuleLabels;
  title: string;
  add: string;
  least: number;
  list: Condition[];
  change: (list: Condition[]) => void;
}
function Conditions({ r, title, add, least, list, change }: ConditionsProps) {
  const set = (i: number, c: Condition) =>
    change(list.map((old, at) => (at === i ? c : old)));
  return (
    <div className="rule-group" role="group" aria-label={title}>
      <h4>{title}</h4>
      {list.map((c, i) => (
        <div className="rule-condition" key={i}>
          <select
            aria-label={r.field}
            value={c.field}
            onChange={(e) => {
              const field = e.target.value as Field;
              set(i, {
                field,
                op: opsFor(field)[0],
                value: field === "attachments" ? "yes" : "",
              });
            }}
          >
            {fields.map((f) => (
              <option key={f} value={f}>
                {r[f]}
              </option>
            ))}
          </select>
          {c.field === "attachments" ? (
            <select
              aria-label={r.value}
              value={c.value}
              onChange={(e) => set(i, { ...c, value: e.target.value })}
            >
              <option value="yes">{r.yes}</option>
              <option value="no">{r.no}</option>
            </select>
          ) : (
            <>
              <select
                aria-label={r.op}
                value={c.op}
                onChange={(e) => set(i, { ...c, op: e.target.value as Op })}
              >
                {opsFor(c.field).map((op) => (
                  <option key={op} value={op}>
                    {r[op]}
                  </option>
                ))}
              </select>
              <input
                aria-label={r.value}
                dir={c.field === "subject" ? "auto" : "ltr"}
                maxLength={maxValue}
                autoComplete="off"
                value={c.value}
                onChange={(e) => set(i, { ...c, value: e.target.value })}
              />
            </>
          )}
          {list.length > least && (
            <button
              type="button"
              className="icon-btn"
              aria-label={r.removeEntry}
              title={r.removeEntry}
              onClick={() => change(list.filter((_, at) => at !== i))}
            >
              <X size={16} />
            </button>
          )}
        </div>
      ))}
      <button
        type="button"
        className="top-chip"
        onClick={() => change([...list, blank])}
      >
        <Plus />
        {add}
      </button>
    </div>
  );
}

interface Props {
  graph: Graph;
  t: Labels;
  r: RuleLabels;
  lang: string;
  login: () => void;
  folders: Folder[];
  folderName: (folder: Folder) => string;
  storageKey: string;
  lockName: string;
  current?: string;
  source?: Message;
  setBusy: (busy: boolean) => void;
  setFolders: (folders: Folder[]) => void;
  // Why the sidebar's list couldn't be read, if it couldn't.
  folderError: unknown;
  close: () => void;
  refresh: () => void;
}
export function Rules({
  graph,
  t,
  r,
  lang,
  login,
  folders: mailFolders,
  folderName,
  storageKey,
  lockName,
  current,
  source,
  setBusy,
  setFolders,
  folderError,
  close,
  refresh,
}: Props) {
  // The sidebar's list is top-level. Rules also need what is inside those.
  const [tree, setTree] = useState<Folder[]>();
  const [treeError, setTreeError] = useState<unknown>();
  const [attempt, retry] = useState(0);
  const walked = useRef<Folder[] | undefined>(undefined);
  const walking = useRef<
    | { graph: Graph; top: Folder[]; stop: AbortController; done: Promise<void> }
    | undefined
  >(undefined);
  const allFolders = tree ?? mailFolders;
  const folders = ruleFolders(allFolders);
  const usable = (id?: string) => folders.find((f) => f.id === id)?.id;
  const firstFolder = usable(current) ?? folders[0]?.id ?? "";
  const dialog = useRef<HTMLDialogElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const stopping = useRef(false);
  const [saved] = useState(() => loadRules(storageKey));
  const [rules, setRules] = useState(saved.rules);
  const [damaged, setDamaged] = useState(saved.damaged);
  const [editing, setEditing] = useState<Rule | undefined>(() => {
    const from = source?.from?.emailAddress.address;
    return from
      ? draftRule(source?.parentFolderId ?? firstFolder, from)
      : undefined;
  });
  const [problem, setProblem] = useState<
    | "storage"
    | "invalid"
    | "importBad"
    | "importFull"
    | "importFailed"
    | "listLarge"
    | "exportLarge"
    | "exportFolders"
  >();
  const [imported, setImported] = useState<{
    count: number;
    rejected: string[];
  }>();
  const [chosen, setChosen] = useState<string>();
  const folder = usable(chosen) ?? firstFolder;
  const [working, setWorking] = useState<"import" | "preview" | "run">();
  const [preview, setPreview] = useState<Preview>();
  const [failure, setFailure] = useState<
    "noRules" | "folders" | "previewFailed" | "expired"
  >();
  const [stopAsked, setStopAsked] = useState(false);
  const [outcomes, setOutcomes] = useState<Outcome[]>();
  const [stop, setStop] = useState<Stop>();
  const count = (n: number) => n.toLocaleString(lang);
  const fill = (text: string, ...values: (string | number)[]) =>
    text.replace(/\{(\d)\}/g, (_, i) => {
      const value = values[Number(i)];
      return typeof value === "number" ? count(value) : value;
    });
  // Isolate a name inside a sentence. It can't change the order around it.
  const isolate = (text: string) =>
    "\u2068" +
    text.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, "") +
    "\u2069";
  // Folder names all run in the page's direction. If each followed its own first
  // letter, two names with their words swapped would look the same.
  const direction = lang === "ar" ? "rtl" : "ltr";
  const isolateFolder = (label: string) =>
    (direction === "rtl" ? "\u2067" : "\u2066") + label + "\u2069";
  const labelsFor = (all: Folder[], resolved: Folder[]) =>
    folderLabels(all, resolved, lang, [r.noMove, r.missing], folderName);
  const labels = labelsFor(allFolders, folders);
  // A preview keeps its own folders, so its names are the ones it checked.
  const previewLabels = preview
    ? labelsFor(preview.folders, ruleFolders(preview.folders))
    : labels;
  const nameOf = (id: string, among = labels) => among.get(id) ?? r.missing;

  useEffect(() => {
    if (!dialog.current?.open) dialog.current?.showModal();
  }, []);
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    // A preview or import has just read all of these itself.
    if (walked.current === mailFolders) return;
    const old = walking.current;
    // A mailbox refresh can end while these are being read. If it says the
    // same, don't read them all again.
    if (
      old?.graph === graph &&
      !old.stop.signal.aborted &&
      sameListing(old.top, mailFolders)
    ) {
      old.top = mailFolders;
      return;
    }
    old?.stop.abort();
    const stop = new AbortController();
    const walk = { graph, top: mailFolders, stop, done: Promise.resolve() };
    walking.current = walk;
    setLoading(true);
    setTreeError(undefined);
    // Requests already on the way count towards the same limit. Let them end.
    walk.done = (old?.done ?? Promise.resolve())
      .then(() => withNested(graph, mailFolders, undefined, stop.signal))
      .then((all) => {
        if (stop.signal.aborted) return;
        walking.current = undefined;
        walked.current = walk.top;
        setTree(all);
        // A message outside the offered folders starts a rule for the first.
        const offered = ruleFolders(all);
        if (!tree?.length && offered.length)
          setEditing(
            (rule) =>
              rule && {
                ...rule,
                folder:
                  offered.find((f) => f.id === rule.folder)?.id ??
                  offered[0].id,
              },
          );
        setLoading(false);
      })
      .catch((error) => {
        if (stop.signal.aborted) return;
        walking.current = undefined;
        setTreeError(error);
        setLoading(false);
      });
  }, [graph, mailFolders, attempt]);
  useEffect(
    () => () => {
      walking.current?.stop.abort();
      walking.current = undefined;
    },
    [],
  );
  function remember(all: Folder[]) {
    const top = all.filter((f) => !f.listedIn);
    // These are newer than what any walk still on its way will find. It stays
    // in `walking`, so that the next one waits for its last requests.
    walking.current?.stop.abort();
    setLoading(false);
    setTreeError(undefined);
    walked.current = top;
    setTree(all);
    setFolders(top);
  }
  // A run ends with a mailbox refresh, and its list is read below again. Stay
  // locked until then. Unlocking in between could swallow a click.
  const [refreshing, setRefreshing] = useState(false);
  useEffect(() => setRefreshing(false), [mailFolders]);
  useEffect(() => {
    if (folderError) setRefreshing(false);
  }, [folderError]);
  const blocked = loading || refreshing || !!treeError;
  useEffect(() => {
    if (working !== "run") return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    addEventListener("beforeunload", warn);
    return () => removeEventListener("beforeunload", warn);
  }, [working]);

  // A preview describes one set of rules in one folder and nothing else.
  function forget() {
    setPreview(undefined);
    setOutcomes(undefined);
    setStop(undefined);
    setFailure(undefined);
  }
  function commit(next: Rule[]) {
    if (working) return false;
    forget();
    setImported(undefined);
    if (!mayReplace(rules, next)) {
      setProblem("listLarge");
      return false;
    }
    if (!saveRules(storageKey, next)) {
      setProblem("storage");
      return false;
    }
    setRules(next);
    setDamaged(false);
    setProblem(undefined);
    return true;
  }
  function edit(rule?: Rule) {
    forget();
    setProblem(undefined);
    setImported(undefined);
    setEditing(rule);
  }
  function saveEditing() {
    const rule = readRule(editing);
    if (
      !rule ||
      !usable(rule.folder) ||
      (rule.actions.move && !usable(rule.actions.move))
    ) {
      setProblem("invalid");
      return;
    }
    const known = rules.some((old) => old.id === rule.id);
    if (
      commit(
        known
          ? rules.map((old) => (old.id === rule.id ? rule : old))
          : [...rules, rule],
      )
    )
      setEditing(undefined);
  }
  function shift(i: number, by: number) {
    const next = [...rules];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    commit(next);
  }
  async function bring(file: File) {
    forget();
    setImported(undefined);
    setProblem(undefined);
    // Hold the list still until the file is in it.
    setWorking("import");
    const text =
      file.size <= maxFile ? await file.text().catch(() => "") : "";
    let found: Awaited<ReturnType<typeof importRules>>;
    try {
      found = await importRules(graph, text, remember);
    } catch {
      setProblem("importFailed");
      return;
    } finally {
      setWorking(undefined);
    }
    if (!found) setProblem("importBad");
    else if (found.rules.length && !commit([...rules, ...found.rules]))
      setProblem("importFull");
    else
      setImported({ count: found.rules.length, rejected: found.rejected });
  }
  function save() {
    const { text, problem } = exportRules(rules, allFolders);
    setProblem(problem);
    if (text === undefined) return;
    const a = document.createElement("a");
    a.download = "bareed-rules.json";
    a.href = URL.createObjectURL(
      new Blob([text], { type: "application/json" }),
    );
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 60000);
  }
  async function check() {
    if (working) return;
    forget();
    setWorking("preview");
    try {
      setPreview(await previewRules(graph, rules, folder, remember));
    } catch (error) {
      setFailure(
        error instanceof RuleError
          ? error.reason
          : error instanceof GraphError && error.status === 401
            ? "expired"
            : "previewFailed",
      );
    } finally {
      setWorking(undefined);
    }
  }
  async function apply() {
    if (working || blocked || outcomes || !folders.length || !preview?.items.length)
      return;
    if (
      !confirm(
        fill(
          r.confirmRun,
          preview.items.length,
          isolateFolder(nameOf(preview.source.id, previewLabels)),
        ) +
          "\n\n" +
          r.warning,
      )
    )
      return;
    stopping.current = false;
    setStopAsked(false);
    setWorking("run");
    setBusy(true);
    try {
      setStop(
        await runRules(
          graph,
          lockName,
          preview,
          setOutcomes,
          () => stopping.current,
        ),
      );
    } catch {
      setStop("failure");
    } finally {
      setWorking(undefined);
      setBusy(false);
      setRefreshing(true);
      refresh();
    }
  }
  const describe = (
    { read, flag, move }: Rule["actions"],
    among = labels,
  ) =>
    [
      read === undefined ? "" : read ? r.markRead : r.markUnread,
      flag === undefined ? "" : flag ? r.flag : r.unflag,
      move === undefined
        ? ""
        : fill(r.moveAction, isolateFolder(nameOf(move, among))),
    ].filter(Boolean);
  const folderOptions = folders.map((f) => (
    <option key={f.id} value={f.id} dir={direction}>
      {nameOf(f.id)}
    </option>
  ));
  const signInAgain = (
    <button className="top-chip" onClick={login}>
      {t.signIn}
    </button>
  );

  return (
    <dialog
      ref={dialog}
      className="rules-dialog"
      dir={direction}
      aria-label={r.rules}
      onCancel={(e) => {
        // File inputs inside also report a cancelled choice.
        if (e.target !== dialog.current) return;
        e.preventDefault();
        if (!working) close();
      }}
      // A browser may close a dialog on a second Escape whatever the page says.
      onClose={(e) => {
        if (e.target !== dialog.current) return;
        if (working) dialog.current.showModal();
        else close();
      }}
    >
      <div className="compose-header">
        <h2 className="compose-title">{r.rules}</h2>
        <button
          className="icon-btn"
          aria-label={t.close}
          title={t.close}
          disabled={!!working}
          onClick={close}
        >
          <X size={16} />
        </button>
      </div>
      <div className="rules-content">
        <p className="rules-note">{r.about}</p>
        {damaged && <p role="alert">{r.damaged}</p>}
        {!loading && !!treeError && (
          <p role="alert">
            {treeError instanceof GraphError && treeError.status === 401 ? (
              <>
                {t.expired} {signInAgain}
              </>
            ) : (
              <>
                {r.foldersFailed}{" "}
                <button className="top-chip" onClick={() => retry((n) => n + 1)}>
                  {t.retry}
                </button>
              </>
            )}
          </p>
        )}
        {!blocked && hasUnlisted(allFolders) && (
          <p className="rules-note">{r.unlisted}</p>
        )}
        {!tree ? (
          loading && <p role="status">{r.loadingFolders}</p>
        ) : !folders.length ? (
          <p role="alert">{r.noFolders}</p>
        ) : editing ? (
          <form
            className="rule-editor"
            onSubmit={(e) => {
              e.preventDefault();
              saveEditing();
            }}
          >
            <h3>
              {rules.some((old) => old.id === editing.id) ? r.edit : r.add}
            </h3>
            <label className="rule-field">
              <span>{r.name}</span>
              <input
                autoFocus
                dir="auto"
                maxLength={maxName}
                value={editing.name}
                onChange={(e) =>
                  setEditing({ ...editing, name: e.target.value })
                }
              />
            </label>
            <label className="rule-field">
              <span>{r.folder}</span>
              <select
                value={usable(editing.folder) ?? ""}
                onChange={(e) =>
                  setEditing({ ...editing, folder: e.target.value })
                }
              >
                {!usable(editing.folder) && (
                  <option value="">{r.missing}</option>
                )}
                {folderOptions}
              </select>
            </label>
            <label className="rule-field">
              <span>{r.mode}</span>
              <select
                value={editing.mode}
                onChange={(e) =>
                  setEditing({
                    ...editing,
                    mode: e.target.value === "any" ? "any" : "all",
                  })
                }
              >
                <option value="all">{r.all}</option>
                <option value="any">{r.any}</option>
              </select>
            </label>
            <Conditions
              r={r}
              title={r.conditions}
              add={r.addCondition}
              least={1}
              list={editing.conditions}
              change={(conditions) => setEditing({ ...editing, conditions })}
            />
            <Conditions
              r={r}
              title={r.exceptions}
              add={r.addException}
              least={0}
              list={editing.exceptions}
              change={(exceptions) => setEditing({ ...editing, exceptions })}
            />
            <div className="rule-group" role="group" aria-label={r.actions}>
              <h4>{r.actions}</h4>
              {(
                [
                  ["read", r.readState, r.markRead, r.markUnread],
                  ["flag", r.flagState, r.flag, r.unflag],
                ] as const
              ).map(([key, label, on, off]) => (
                <label className="rule-field" key={key}>
                  <span>{label}</span>
                  <select
                    value={String(editing.actions[key] ?? "")}
                    onChange={(e) =>
                      setEditing({
                        ...editing,
                        actions: {
                          ...editing.actions,
                          [key]: e.target.value
                            ? e.target.value === "true"
                            : undefined,
                        },
                      })
                    }
                  >
                    <option value="">{r.keep}</option>
                    <option value="true">{on}</option>
                    <option value="false">{off}</option>
                  </select>
                </label>
              ))}
              <label className="rule-field">
                <span>{r.moveTo}</span>
                <select
                  value={editing.actions.move ?? ""}
                  onChange={(e) =>
                    setEditing({
                      ...editing,
                      actions: {
                        ...editing.actions,
                        move: e.target.value || undefined,
                      },
                    })
                  }
                >
                  <option value="">{r.noMove}</option>
                  {editing.actions.move && !usable(editing.actions.move) && (
                    <option value={editing.actions.move}>{r.missing}</option>
                  )}
                  {folderOptions}
                </select>
              </label>
              <label className="rule-check">
                <input
                  type="checkbox"
                  checked={editing.stop}
                  onChange={(e) =>
                    setEditing({ ...editing, stop: e.target.checked })
                  }
                />
                {r.stop}
              </label>
            </div>
            {problem && <p role="alert">{r[problem]}</p>}
            <div className="rules-buttons">
              <button type="submit" className="send-btn">
                {r.saveRule}
              </button>
              <button
                type="button"
                className="top-chip"
                onClick={() => edit(undefined)}
              >
                {r.cancel}
              </button>
            </div>
          </form>
        ) : (
          <>
            {/* Nothing that decides a run may change during one. */}
            <fieldset disabled={!!working || blocked}>
              {!rules.length && <p className="rules-note">{r.none}</p>}
              <ol className="rules-list">
                {rules.map((rule, i) => (
                  <li key={rule.id}>
                    <input
                      type="checkbox"
                      aria-label={r.enabled}
                      title={r.enabled}
                      checked={rule.enabled}
                      onChange={(e) =>
                        commit(
                          rules.map((old) =>
                            old === rule
                              ? { ...rule, enabled: e.target.checked }
                              : old,
                          ),
                        )
                      }
                    />
                    <div className="rule-summary">
                      <bdi>{rule.name}</bdi>
                      <span>
                        <bdi dir={direction}>{nameOf(rule.folder)}</bdi>
                        {" · "}
                        {describe(rule.actions).join(" · ")}
                      </span>
                    </div>
                    <div className="rule-tools">
                      {(
                        [
                          [r.up, ArrowUp, i === 0, () => shift(i, -1)],
                          [
                            r.down,
                            ArrowDown,
                            i === rules.length - 1,
                            () => shift(i, 1),
                          ],
                          [r.edit, Pencil, false, () => edit(rule)],
                          [
                            r.remove,
                            Trash2,
                            false,
                            () => {
                              if (
                                confirm(
                                  fill(r.confirmRemove, isolate(rule.name)),
                                )
                              )
                                commit(rules.filter((old) => old !== rule));
                            },
                          ],
                        ] as const
                      ).map(([label, Icon, disabled, act]) => (
                        <button
                          key={label}
                          className="icon-btn"
                          aria-label={label}
                          title={label}
                          disabled={disabled}
                          onClick={act}
                        >
                          <Icon size={16} />
                        </button>
                      ))}
                    </div>
                  </li>
                ))}
              </ol>
              {problem && <p role="alert">{r[problem]}</p>}
              {imported && (
                <div role="status">
                  {!!imported.count && (
                    <p>{fill(r.imported, imported.count)}</p>
                  )}
                  {!!imported.rejected.length && (
                    <>
                      <p>{fill(r.rejected, imported.rejected.length)}</p>
                      <ul className="rules-rejected">
                        {imported.rejected.map((name, i) => (
                          <li key={i}>
                            <bdi>{name}</bdi>
                          </li>
                        ))}
                      </ul>
                    </>
                  )}
                </div>
              )}
              <div className="rules-buttons">
                <button
                  className="top-chip"
                  onClick={() => edit(draftRule(firstFolder))}
                >
                  <Plus />
                  {r.add}
                </button>
                <button
                  className="top-chip"
                  onClick={() => fileInput.current?.click()}
                >
                  <Upload />
                  {r.importRules}
                </button>
                <button
                  className="top-chip"
                  disabled={!rules.length}
                  onClick={save}
                >
                  <Download />
                  {r.exportRules}
                </button>
                <input
                  ref={fileInput}
                  type="file"
                  accept=".json,application/json"
                  hidden
                  onChange={(e) => {
                    const file = e.target.files?.[0];
                    e.target.value = "";
                    if (file) void bring(file);
                  }}
                />
              </div>
              <div className="rules-run">
                <h3>{r.run}</h3>
                <p className="rules-note">{r.limits}</p>
                <label className="rule-field">
                  <span>{r.runFolder}</span>
                  <select
                    value={folder}
                    onChange={(e) => {
                      forget();
                      setChosen(e.target.value);
                    }}
                  >
                    {folderOptions}
                  </select>
                </label>
                <button className="send-btn" onClick={check}>
                  {r.preview}
                </button>
              </div>
            </fieldset>
            {working === "preview" && <p role="status">{r.previewing}</p>}
            {working === "import" && <p role="status">{t.working}</p>}
            {failure && (
              <p role="alert">
                {failure === "expired" ? t.expired : r[failure]}{" "}
                {failure === "expired" && signInAgain}
              </p>
            )}
          </>
        )}
        {/* What a run did stays readable whatever the folder list says now. */}
        {preview && (
          <section className="rules-preview" aria-label={r.preview}>
            <h3>
              <bdi dir={direction}>
                {nameOf(preview.source.id, previewLabels)}
              </bdi>
            </h3>
            <p>
              {fill(r.scanned, preview.scanned)}{" "}
              {preview.truncated ? r.truncated : r.complete}{" "}
              <strong>{fill(r.wouldChange, preview.items.length)}</strong>
            </p>
            <p className="rules-note">
              {fill(r.summary, preview.none, preview.noop, preview.drafts)}
            </p>
            {!!preview.incomplete && (
              <p>{fill(r.incomplete, preview.incomplete)}</p>
            )}
            {!!preview.conflict && (
              <p>{fill(r.conflict, preview.conflict)}</p>
            )}
            {working === "run" ? (
              <div className="rules-buttons">
                <span role="status">
                  {stopAsked ? r.stopping : r.running}
                </span>
                <button
                  className="top-chip"
                  disabled={stopAsked}
                  onClick={() => {
                    stopping.current = true;
                    setStopAsked(true);
                  }}
                >
                  {r.stopRun}
                </button>
              </div>
            ) : outcomes ? (
              <div role="status" className="rules-result">
                <p>
                  {stop ? r[stop] : r.finished}{" "}
                  {stop === "expired" && signInAgain}
                </p>
                <ul>
                  {outcomeOrder.map((kind) => {
                    const n = outcomes.filter((o) => o === kind).length;
                    return (
                      !!n && (
                        <li key={kind}>
                          {r[kind]}: {count(n)}
                        </li>
                      )
                    );
                  })}
                </ul>
              </div>
            ) : (
              !!folders.length &&
              !!preview.items.length && (
                <>
                  <p>{r.warning}</p>
                  <button
                    className="send-btn"
                    disabled={blocked}
                    onClick={apply}
                  >
                    {fill(r.apply, preview.items.length)}
                  </button>
                </>
              )
            )}
            <ul className="rules-rows">
              {preview.items.map(({ mail, change, rules: names }, i) => (
                <li key={mail.id}>
                  <span dir="auto">{mail.subject || t.noSubject}</span>
                  <bdi className="rules-note">{mail.from ?? "—"}</bdi>
                  <span>{describe(change, previewLabels).join(" · ")}</span>
                  <span className="rules-note">
                    {names.map((name, n) => (
                      <span key={n}>
                        {n > 0 && " · "}
                        <bdi>{name}</bdi>
                      </span>
                    ))}
                  </span>
                  {outcomes && <strong>{r[outcomes[i]]}</strong>}
                </li>
              ))}
            </ul>
          </section>
        )}
      </div>
    </dialog>
  );
}
function draftRule(folder: string, from = ""): Rule {
  return {
    id: crypto.randomUUID(),
    name: from,
    enabled: true,
    folder,
    mode: "all",
    conditions: [{ ...blank, value: from }],
    exceptions: [],
    actions: {},
    stop: false,
  };
}
