import { useEffect, useRef, useState } from "react";
import type { AccountInfo } from "@azure/msal-browser";
import { ListOrdered, X } from "lucide-react";
import type { Client } from "./auth";
import type { Folder, Graph } from "./graph";
import { distinctFolders, folderLabels, hasUnlisted, withNested } from "./ruleFolders";
import { allowRules, manageScope, prepareRules, readScope } from "./ruleAuth";
import { expired, RuleReader, RuleWriter, type Outcome } from "./ruleGraph";
import { ruleLabels, type RuleLabels } from "./ruleLabels";
import {
  blank, editable, equal, fields, neighbor, ordered, record,
  targets, validForm, type Change, type Form, type Rule,
} from "./rules";
import "./serverRules.css";

interface Props {
  account: AccountInfo;
  client: Client;
  graph: Graph;
  lang: string;
  disabled: boolean;
}

export function ServerRules(props: Props) {
  const [open, setOpen] = useState(false);
  const t = props.lang === "ar" ? ruleLabels.ar : ruleLabels.en;
  return (
    <>
      <button className="folder-item" disabled={props.disabled}
        aria-haspopup="dialog" onClick={() => setOpen(true)}>
        <span className="folder-label">
          <ListOrdered className="folder-icon" /> {t.title}
        </span>
      </button>
      {open && <RulesDialog {...props} t={t} close={() => setOpen(false)} />}
    </>
  );
}

function describe(value: unknown, t: RuleLabels) {
  if (typeof value === "string" || typeof value === "number") return String(value);
  if (record(value)) {
    const email = value.emailAddress;
    if (record(email) && typeof email.address === "string") return email.address;
    if (typeof value.minimumSize === "number" || typeof value.maximumSize === "number")
      return [value.minimumSize, value.maximumSize]
        .map((n) => typeof n === "number" ? String(n) : "…").join(" – ");
  }
  return t.unknownField;
}

function Summary({ rule, labels, direction, t }: {
  rule: Partial<Rule>; labels: ReadonlyMap<string, string>; t: RuleLabels;
  direction: "rtl" | "ltr";
}) {
  return (
    <dl>
      {(["conditions", "exceptions", "actions"] as const).map((group) => {
        const data = rule[group];
        const entries = record(data) ? Object.entries(data).filter(([key, v]) =>
          key !== "stopProcessingRules" && v != null && v !== false &&
          (!Array.isArray(v) || v.length > 0)) : [];
        return (
          <div key={group}>
            <dt>{t[group]}</dt>
            <dd>
              {!entries.length && (data != null && !record(data) ? t.unknownField : t.none)}
              {entries.map(([key, v]) => {
                if (!Object.hasOwn(t.fields, key)) return <div key={key}>{t.unknownField}</div>;
                const label = t.fields[key as keyof typeof t.fields];
                if (key === "moveToFolder" || key === "copyToFolder") {
                  const name = typeof v === "string" && labels.get(v);
                  return <div key={key}>{label} <bdi dir={direction}>{name || t.unresolved}</bdi></div>;
                }
                const detail = (Array.isArray(v) ? v : [v]).map((x) => describe(x, t)).join(", ");
                return <div key={key}>{label} {v !== true && <bdi>{detail}</bdi>}</div>;
              })}
              {group === "actions" &&
                <div>{data?.stopProcessingRules === true ? t.stop : t.proceed}</div>}
            </dd>
          </div>
        );
      })}
    </dl>
  );
}

type Editing = { rule?: Rule; form: Form };
type Notice = Outcome | "denied" | "expired" | "failed";

function RulesDialog({ account, client, graph, lang, t, close }:
  Props & { t: RuleLabels; close: () => void }) {
  const modal = useRef<HTMLDialogElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const [session] = useState(() => new AbortController());
  const [popup, setPopup] = useState<Client>();
  const [attempt, setAttempt] = useState<AbortController>();
  const [folders, setFolders] = useState<Folder[]>([]);
  const direction: "rtl" | "ltr" = lang === "ar" ? "rtl" : "ltr";
  // Read-only rules can also name folders outside the allowed move targets.
  const labels = folderLabels(folders, distinctFolders(folders), lang, [t.stay, t.unresolved]);
  const [reader, setReader] = useState<RuleReader>();
  const [writer, setWriter] = useState<RuleWriter>();
  const [rules, setRules] = useState<Rule[]>();
  const [editing, setEditing] = useState<Editing>();
  const [review, setReview] = useState<Change>();
  const [notice, setNotice] = useState<Notice>();
  const [busy, setBusy] = useState<"permission" | "read" | "write">();
  const writing = useRef(false);
  const ambiguous = rules && !ordered(rules);
  const mode = review ? "review" : editing ? "editor" : "list";

  useEffect(() => {
    const el = modal.current!;
    el.showModal();
    return () => {
      session.abort();
      el.close();
    };
  }, [session]);
  // Initialize before the click so the popup can open in the user gesture.
  useEffect(() => {
    if (popup || attempt || writer) return;
    let active = true;
    prepareRules(client).then(
      (app) => { if (active) setPopup(app); },
      () => { if (active) setNotice("denied"); },
    );
    return () => { active = false; };
  }, [client, popup, attempt, writer]);
  useEffect(() => {
    heading.current?.focus();
    modal.current?.scrollTo(0, 0);
  }, [mode, notice]);

  function dismiss() {
    if (writing.current) return;
    session.abort();
    modal.current?.close();
    close();
  }
  function revoke() {
    setWriter(undefined);
    setReader(undefined);
    setRules(undefined);
  }
  async function load(source: RuleReader) {
    setBusy("read");
    setNotice(undefined);
    cancel();
    setRules(undefined);
    setFolders([]);
    try {
      const fresh = await source.list();
      if (session.signal.aborted) return;
      try {
        setFolders(await withNested(graph, await graph.folders(true),
          undefined, session.signal));
        setRules(fresh);
      } catch {
        setNotice("mailFolders");
      }
    } catch (error) {
      setRules(undefined);
      if (expired(error)) revoke();
      setNotice(expired(error) ? "expired" : "failed");
    } finally {
      setBusy(undefined);
    }
  }
  async function allow(scope: typeof readScope | typeof manageScope) {
    if (!popup || attempt) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, session.signal]);
    setAttempt(controller);
    setPopup(undefined);
    setBusy("permission");
    setNotice(undefined);
    try {
      const token = await allowRules(client, popup, account, scope, signal);
      if (signal.aborted) return;
      if (scope === readScope) {
        const source = new RuleReader(token, account);
        setReader(source);
        await load(source);
      } else {
        setWriter(new RuleWriter(token));
      }
    } catch {
      if (!signal.aborted) setNotice("denied");
    } finally {
      if (!signal.aborted) {
        setAttempt(undefined);
        setBusy(undefined);
      }
    }
  }
  async function apply() {
    if (!reader || !writer || !review || !rules || writing.current) return;
    writing.current = true;
    setBusy("write");
    setReview(undefined);
    setEditing(undefined);
    setNotice(undefined);
    try {
      const result = await writer.change(reader, graph, rules, folders, review);
      setRules(result.rules);
      if (result.expired) revoke();
      setNotice(result.expired && result.outcome === "rejected" ? "expired" : result.outcome);
    } catch {
      setRules(undefined);
      setNotice("unknown");
    } finally {
      writing.current = false;
      setBusy(undefined);
    }
  }
  function cancel() {
    setReview(undefined);
    setEditing(undefined);
  }
  function controls(rule: Rule, form: Form) {
    if (!writer || !rules || ambiguous) return null;
    const kinds = [rule.isEnabled ? "disable" : "enable", "earlier", "later", "remove"] as const;
    return (
      <div className="rule-tools">
        <button onClick={() => setEditing({ rule, form })}>{t.edit}</button>
        {kinds.map((kind) => {
          const other = (kind === "earlier" || kind === "later") &&
            neighbor(rules, rule, kind);
          return (
            <button key={kind}
              disabled={other !== false && (!other || !editable(other, folders))}
              onClick={() => setReview({ kind, rule })}>
              {t[kind]}
            </button>
          );
        })}
      </div>
    );
  }
  function editor({ form, rule }: Editing) {
    const before = rule && editable(rule, folders);
    const update = (delta: Partial<Form>) =>
      setEditing({ rule, form: { ...form, ...delta } });
    const valid = validForm(form, folders) && !equal(before, form) &&
      (!before?.from || !!form.from) && (!before?.subject || !!form.subject) &&
      (!before?.folder || !!form.folder);
    return (
      <form autoComplete="off" onSubmit={(event) => {
        event.preventDefault();
        if (valid) setReview(rule ? { kind: "edit", rule, form } : { kind: "create", form });
      }}>
        {!rule && <p>{t.disabledFirst}</p>}
        <p>{t.limits}</p>
        <label>{t.name}
          <input required maxLength={100} dir="auto" value={form.name}
            onChange={(e) => update({ name: e.target.value })} />
        </label>
        <label>{t.from}
          <input type="email" dir="ltr" required={!!before?.from} value={form.from}
            onChange={(e) => update({ from: e.target.value })} />
        </label>
        <label>{t.subject}
          <input maxLength={255} dir="auto" required={!!before?.subject} value={form.subject}
            onChange={(e) => update({ subject: e.target.value })} />
        </label>
        <label>{t.move}
          <select dir={direction} value={form.folder} onChange={(e) => update({ folder: e.target.value })}>
            {!before?.folder && <option dir={direction} value="">{t.stay}</option>}
            {targets(folders).map((f) =>
              <option key={f.id} dir={direction} value={f.id}>{labels.get(f.id)}</option>)}
          </select>
        </label>
        <label><input type="checkbox" checked={form.read}
          onChange={(e) => update({ read: e.target.checked })} /> {t.mark}</label>
        <label><input type="checkbox" checked={form.stop}
          onChange={(e) => update({ stop: e.target.checked })} /> {t.stop}</label>
        <div className="rule-tools">
          <button type="submit" className="primary" disabled={!valid}>{t.review}</button>
          <button type="button" onClick={cancel}>{t.cancel}</button>
        </div>
      </form>
    );
  }
  function confirmation(change: Change) {
    const old = "rule" in change ? change.rule : undefined;
    const rule = "form" in change ? {
      ...old, ...fields(change.form, old, old && editable(old, folders)),
      displayName: change.form.name,
    } : change.rule;
    const other = (change.kind === "earlier" || change.kind === "later") &&
      neighbor(rules!, change.rule, change.kind);
    return (
      <>
        <p>{change.kind === "create" ? t.disabledFirst : t.warning}</p>
        <h3>{t[change.kind]} · <bdi>{rule.displayName}</bdi></h3>
        {other && <p>{old?.sequence} → {other.sequence} · <bdi>{other.displayName}</bdi></p>}
        <Summary {...{ rule, labels, direction, t }} />
        <div className="rule-tools">
          <button className="primary" onClick={apply}>{t.confirm}</button>
          <button onClick={cancel}>{t.cancel}</button>
        </div>
      </>
    );
  }
  return (
    <dialog className="server-rules" dir={direction} ref={modal} aria-labelledby="rules-title"
      onCancel={(e) => { e.preventDefault(); dismiss(); }}>
      <header>
        <h2 id="rules-title" ref={heading} tabIndex={-1}>{t.title}</h2>
        <button aria-label={t.close} disabled={busy === "write"} onClick={dismiss}><X size={18} /></button>
      </header>
      <bdi>{account.username}</bdi>
      <p role="status">{busy ? t.busy : mode === "list" && notice && t[notice]}</p>
      {busy === "permission" && attempt && (
        <>
          <p>{t.waiting}</p>
          <button onClick={() => {
            attempt.abort();
            setAttempt(undefined);
            setBusy(undefined);
          }}>{t.cancelAccess}</button>
        </>
      )}
      {!busy && (review ? confirmation(review) : editing ? editor(editing) : (
        <>
          <p>{t.intro}</p>
          <p>{t.access} <bdi>{reader ? manageScope : readScope}</bdi></p>
          <div className="rule-tools">
            {!reader ? <button className="primary" disabled={!popup} onClick={() => allow(readScope)}>{t.read}</button> :
              <button onClick={() => load(reader)}>{t.refresh}</button>}
            {rules && !ambiguous && (!writer ?
              <button disabled={!popup} onClick={() => allow(manageScope)}>{t.manage}</button> :
              <button className="primary" onClick={() => setEditing({ form: blank })}>{t.create}</button>)}
          </div>
          {ambiguous && <p role="alert">{t.ambiguous}</p>}
          {rules && hasUnlisted(folders) && <p>{t.unlisted}</p>}
          {rules?.length === 0 && <p>{t.empty}</p>}
          <ol>
            {rules?.map((rule, i) => {
              const form = !ambiguous && editable(rule, folders);
              return (
                <li key={i}>
                  <h3>{Number.isInteger(rule.sequence) ? rule.sequence : "?"} · <bdi>
                    {typeof rule.displayName === "string" ? rule.displayName : t.unnamed}
                  </bdi></h3>
                  <p>{typeof rule.isEnabled !== "boolean" ? t.unknownField :
                    rule.isEnabled ? t.enabled : t.disabled}
                    {rule.hasError === true && " · " + t.error}
                    {rule.isReadOnly === true && " · " + t.readonly}
                    {!form && " · " + t.locked}
                  </p>
                  <Summary {...{ rule, labels, direction, t }} />
                  {form && controls(rule, form)}
                </li>
              );
            })}
          </ol>
        </>
      ))}
    </dialog>
  );
}
