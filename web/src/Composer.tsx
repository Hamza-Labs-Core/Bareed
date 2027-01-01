import { useRef, useState } from "react";
import { Paperclip, Send, Trash2, X } from "lucide-react";
import {
  GraphError,
  draftRecipients,
  validId,
  type Draft,
  type Graph,
} from "./graph";
import type { Labels } from "./labels";

const fileLimit = 2 * 1024 * 1024;

export function recover(key: string): Draft | null {
  try {
    const data = sessionStorage.getItem(key);
    if (!data) return null;
    const draft: Omit<Draft, "cc" | "bcc"> & { cc?: string; bcc?: string } =
      JSON.parse(data);
    if (
      !draft ||
      typeof draft.body !== "string" ||
      typeof draft.subject !== "string" ||
      typeof draft.to !== "string" ||
      (draft.cc !== undefined && typeof draft.cc !== "string") ||
      (draft.bcc !== undefined && typeof draft.bcc !== "string") ||
      (draft.replyId !== undefined && !validId(draft.replyId)) ||
      (draft.pending !== undefined && !validId(draft.pending)) ||
      (draft.rejected !== undefined &&
        (draft.pending !== undefined ||
          !draft.rejected ||
          !validId(draft.rejected.id) ||
          !validId(draft.rejected.changeKey) ||
          (draft.rejected.edited !== undefined &&
            typeof draft.rejected.edited !== "boolean"))) ||
      !Array.isArray(draft.files)
    )
      return null;
    let total = 0;
    for (const file of draft.files) {
      if (
        !file ||
        typeof file.name !== "string" ||
        typeof file.contentType !== "string" ||
        typeof file.contentBytes !== "string" ||
        !Number.isSafeInteger(file.size) ||
        file.size < 0 ||
        (total += file.size) > fileLimit ||
        atob(file.contentBytes).length !== file.size
      )
        return null;
    }
    // Drafts saved before Cc and Bcc existed had neither. Keep their locks.
    return { ...draft, cc: draft.cc ?? "", bcc: draft.bcc ?? "" };
  } catch {
    return null;
  }
}
function encode(file: File): Promise<Draft["files"][number]> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = reject;
    reader.onload = () =>
      resolve({
        name: file.name,
        size: file.size,
        contentType: file.type || "application/octet-stream",
        contentBytes: String(reader.result).split(",")[1],
      });
    reader.readAsDataURL(file);
  });
}
interface Props {
  graph: Graph;
  t: Labels;
  draft: Draft;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  save: (draft: Draft | null) => boolean;
  stored: boolean;
  pristine: boolean;
  close: () => void;
  sent: () => void;
  login: () => void;
}

export function Composer({
  graph,
  t,
  draft,
  busy,
  setBusy,
  save,
  stored,
  pristine,
  close,
  sent,
  login,
}: Props) {
  const [problem, setProblem] = useState<keyof Labels>();
  const files = useRef<HTMLInputElement>(null);
  const fields = useRef<HTMLDivElement>(null);
  const editable = !draft.pending && !busy;
  function edit(changes: Partial<Draft>) {
    if (!editable) return;
    const rejected = draft.rejected && { ...draft.rejected, edited: true };
    if (!save({ ...draft, ...changes, rejected })) setProblem("storage");
    else if (problem !== "expired") setProblem(undefined);
  }
  async function attach(chosen: File[]) {
    if (
      [...draft.files, ...chosen].reduce((sum, f) => sum + f.size, 0) >
      fileLimit
    ) {
      setProblem("limit");
      return;
    }
    setBusy(true);
    try {
      edit({
        files: [...draft.files, ...(await Promise.all(chosen.map(encode)))],
      });
    } catch {
      setProblem("storage");
    } finally {
      setBusy(false);
    }
  }
  async function check(id: string, poll = false) {
    setBusy(true);
    try {
      if (await graph.confirmed(id, poll)) {
        save(null);
        sent();
      } else setProblem("pending");
    } catch (error) {
      setProblem(
        error instanceof GraphError && error.status === 401
          ? "expired"
          : "pending",
      );
    } finally {
      setBusy(false);
    }
  }
  async function send() {
    const recipients = draftRecipients(draft);
    if (typeof recipients === "string") {
      setProblem(recipients);
      return;
    }
    if (
      !editable ||
      fields.current?.querySelector("input:invalid") ||
      !draft.body.trim()
    ) {
      setProblem("required");
      return;
    }
    if (!save(draft)) {
      setProblem("storage");
      return;
    }
    setBusy(true);
    setProblem(undefined);
    let prepared: Draft["rejected"];
    try {
      prepared = await graph.prepare(draft);
      const { id } = prepared;
      // Persist the lock *before* handing the message to Graph. A reload or
      // lost response can then only check Sent, never submit the draft again.
      if (!save({ ...draft, rejected: undefined, pending: id })) {
        save(draft);
        setProblem("storage");
        return;
      }
      await graph.submit(id);
      await check(id, true);
    } catch (error) {
      const status = error instanceof GraphError ? error.status : undefined;
      // Status 0 is local token acquisition failure, before fetch. A lost
      // response, timeout or server error must keep the persisted send lock.
      if (prepared && (status === 0 || status === 400 || status === 401)) {
        save({ ...draft, rejected: prepared });
        setProblem(status === 401 ? "expired" : "rejected");
      } else {
        setProblem(
          status === 401 ? "expired" : prepared ? "pending" : "prepareError",
        );
      }
    } finally {
      setBusy(false);
    }
  }
  const title = draft.replyId ? t.reply : t.compose;
  const status = !stored
    ? "storage"
    : (problem ??
      (draft.pending
        ? "pending"
        : draft.rejected?.edited
          ? "newCopy"
          : draft.rejected
            ? "rejected"
            : undefined));
  return (
    <section role="dialog" aria-label={title} className="compose-sheet open">
      <div className="compose-header">
        <div className="compose-title">
          {title}
          <span className="draft-status">
            {busy ? t.working : stored && !pristine ? t.save : ""}
          </span>
        </div>
        <button
          className="icon-btn"
          disabled={busy || !stored}
          aria-label={t.close}
          onClick={close}
        >
          <X size={16} />
        </button>
      </div>
      <div className="compose-fields" ref={fields}>
        {(["to", "cc", "bcc"] as const).map((field) => (
          <label key={field} className="compose-field compose-recipients">
            <span>{t[field]}</span>
            <input
              type="email"
              required={field === "to"}
              multiple
              autoFocus={field === "to" && !draft.replyId}
              dir="ltr"
              value={draft[field]}
              disabled={!editable}
              onChange={(e) => edit({ [field]: e.target.value })}
            />
          </label>
        ))}
        <input
          className="compose-field"
          dir="auto"
          placeholder={t.subject}
          aria-label={t.subject}
          value={draft.subject}
          disabled={!editable}
          onChange={(e) => edit({ subject: e.target.value })}
        />
        <textarea
          autoFocus={!!draft.replyId}
          className="compose-body"
          dir="auto"
          aria-label={t.body}
          placeholder={draft.replyId ? t.replyBody : t.placeholder}
          value={draft.body}
          disabled={!editable}
          onChange={(e) => edit({ body: e.target.value })}
        />
        {draft.files.map((file, i) => (
          <button
            key={i}
            className="attachment-card"
            disabled={!editable}
            aria-label={t.remove + " " + file.name}
            onClick={() =>
              edit({ files: draft.files.filter((_, n) => i !== n) })
            }
          >
            <Paperclip size={14} />
            <bdi>{file.name}</bdi>
            {editable && <X size={14} />}
          </button>
        ))}
        {status && (
          <p className="compose-field" role="status">
            {t[status]}
          </p>
        )}
      </div>
      <div className="compose-footer">
        <button
          className="icon-btn"
          disabled={busy}
          aria-label={t.discard}
          onClick={() => {
            if (confirm(t.confirmDiscard)) {
              save(null);
              close();
            }
          }}
        >
          <Trash2 size={16} />
        </button>
        {editable && (
          <button
            className="icon-btn"
            title={t.attach}
            aria-label={t.attach}
            onClick={() => files.current?.click()}
          >
            <Paperclip size={16} />
          </button>
        )}
        <input
          hidden
          ref={files}
          type="file"
          multiple
          disabled={!editable}
          onChange={(e) => {
            attach(Array.from(e.target.files ?? []));
            e.target.value = "";
          }}
        />
        {problem === "expired" ? (
          <button
            className="send-btn"
            disabled={busy || !stored}
            onClick={login}
          >
            {t.signIn}
          </button>
        ) : draft.pending ? (
          <button
            className="send-btn"
            disabled={busy}
            onClick={() => check(draft.pending!)}
          >
            {t.check}
          </button>
        ) : (
          <button className="send-btn" disabled={!editable} onClick={send}>
            <Send />
            {t.send}
          </button>
        )}
      </div>
    </section>
  );
}
