import { useEffect, useState } from "react";
import { ArrowLeft, ArrowRight, FileText, ListFilter, Reply } from "lucide-react";
import {
  GraphError,
  type Graph,
  type Message,
  type Attachment,
  type Recipient,
} from "./graph";
import type { Labels } from "./labels";

export function sender(m: Message) {
  return m.from?.emailAddress.name || m.from?.emailAddress.address || "—";
}
export function addresses(items?: Recipient[]) {
  return items?.map((r) => r.emailAddress.address).join(", ") ?? "";
}
export function Failure({
  error,
  t,
  retry,
  login,
}: {
  error: unknown;
  t: Labels;
  retry: () => void;
  login: () => void;
}) {
  const expired = error instanceof GraphError && error.status === 401;
  return (
    <div className="empty-state" role="alert">
      {expired ? t.expired : t.failure}{" "}
      <button className="top-chip" onClick={expired ? login : retry}>
        {expired ? t.signIn : t.retry}
      </button>
    </div>
  );
}
interface Props {
  id: string;
  graph: Graph;
  lang: string;
  t: Labels;
  login: () => void;
  back: () => void;
  reply: (message: Message) => void;
  createRule: (message: Message) => void;
  createRuleLabel: string;
}
export function Reader({
  id,
  graph,
  lang,
  t,
  login,
  back,
  reply,
  createRule,
  createRuleLabel,
}: Props) {
  const [message, setMessage] = useState<Message>();
  const [attachments, setAttachments] = useState<Attachment[]>([]);
  const [error, setError] = useState<unknown>();
  const [downloadError, setDownloadError] = useState<unknown>();
  const [downloading, setDownloading] = useState(false);
  const [version, refresh] = useState(0);
  useEffect(() => {
    let active = true;
    setError(undefined);
    graph
      .read(id)
      .then(async (mail) => {
        if (!active) return;
        setMessage(mail);
        if (mail.hasAttachments) {
          const files = await graph.attachments(id);
          if (active) setAttachments(files);
        }
      })
      .catch((err) => {
        if (active) setError(err);
      });
    return () => {
      active = false;
    };
  }, [graph, id, version]);
  return (
    <section className="reading-pane mobile-open">
      <div className="reading-mobile-bar">
        <button className="back-btn" onClick={back}>
          {lang === "ar" ? <ArrowRight size={16} /> : <ArrowLeft size={16} />}
          {t.back}
        </button>
      </div>
      <div className="reading-inner">
        {message ? (
          <>
            <h2 className="msg-subject" dir="auto">
              {message.subject || t.noSubject}
            </h2>
            <div className="msg-header">
              <div className="msg-sender-block">
                <div className="msg-avatar">{sender(message)[0]}</div>
                <div className="msg-sender-info">
                  <bdi className="msg-sender-name">{sender(message)}</bdi>
                  <span className="msg-recipient">
                    {t.from} <bdi>{message.from?.emailAddress.address}</bdi>
                  </span>
                  <span className="msg-recipient">
                    {t.to} <bdi>{addresses(message.toRecipients)}</bdi>
                  </span>
                </div>
              </div>
              <span className="msg-date">
                {message.receivedDateTime &&
                  new Date(message.receivedDateTime).toLocaleString(lang, {
                    dateStyle: "medium",
                    timeStyle: "short",
                  })}
              </span>
            </div>
            <div className="msg-body" dir="auto">
              {message.body?.content ?? message.bodyPreview}
            </div>
            {attachments.length > 0 && (
              <div className="attachments-wrap">
                {attachments.map((file) => {
                  const supported =
                    file["@odata.type"] === "#microsoft.graph.fileAttachment" &&
                    file.size <= 25 * 1024 * 1024;
                  return (
                    <button
                      key={file.id}
                      className="attachment-card"
                      disabled={!supported || downloading}
                      onClick={async () => {
                        setDownloading(true);
                        setDownloadError(undefined);
                        try {
                          await graph.download(id, file);
                        } catch (error) {
                          setDownloadError(error);
                        } finally {
                          setDownloading(false);
                        }
                      }}
                    >
                      <span className="attachment-icon">
                        <FileText size={16} />
                      </span>
                      <span className="attachment-info">
                        <bdi className="attachment-name">{file.name}</bdi>
                        <span className="attachment-size">
                          {supported
                            ? Math.ceil(file.size / 1024) + " KB"
                            : t.unsupported}
                        </span>
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
            {downloadError instanceof GraphError &&
            downloadError.status === 401 ? (
              <div role="alert">
                {t.expired}{" "}
                <button className="top-chip" onClick={login}>
                  {t.signIn}
                </button>
              </div>
            ) : downloadError ? (
              <span role="alert">{t.downloadError}</span>
            ) : null}
            {!message.isDraft &&
              (!!message.replyTo?.length || !!message.from) && (
                <div className="reply-actions">
                  <button className="send-btn" onClick={() => reply(message)}>
                    <Reply />
                    {t.reply}
                  </button>
                  {message.from?.emailAddress.address && (
                    <button
                      className="top-chip"
                      onClick={() => createRule(message)}
                    >
                      <ListFilter />
                      {createRuleLabel}
                    </button>
                  )}
                </div>
              )}
          </>
        ) : !error ? (
          <p role="status">{t.loading}</p>
        ) : null}
        {!!error && (
          <Failure
            {...{ error, t, login }}
            retry={() => refresh(version + 1)}
          />
        )}
      </div>
    </section>
  );
}
