// Browser counterpart of src/provider/graph.rs. Keep the immutable ID from
// creation through handover, including on every paged request and Sent lookup.
const root = "https://graph.microsoft.com/v1.0/me";
const quote = encodeURIComponent;
const fields =
  "id,subject,from,toRecipients,bodyPreview,receivedDateTime,isRead,hasAttachments,isDraft";
export interface Recipient {
  emailAddress: { address: string; name?: string };
}
export interface Message {
  id: string;
  subject?: string;
  from?: Recipient;
  toRecipients?: Recipient[];
  replyTo?: Recipient[];
  bodyPreview?: string;
  receivedDateTime?: string;
  isRead: boolean;
  hasAttachments: boolean;
  isDraft: boolean;
  body?: { contentType: string; content: string };
}
export interface Attachment {
  id: string;
  name: string;
  size: number;
  "@odata.type": string;
}
export interface Folder {
  id: string;
  displayName: string;
  unreadItemCount: number;
  role?: Role;
}
export interface Page<T> {
  value: T[];
  "@odata.nextLink"?: string;
}
export interface Draft {
  to: string;
  subject: string;
  body: string;
  replyId?: string;
  files: {
    name: string;
    contentType: string;
    contentBytes: string;
    size: number;
  }[];
  pending?: string;
}
const roles = [
  "inbox",
  "sentitems",
  "drafts",
  "archive",
  "deleteditems",
  "junkemail",
  "outbox",
] as const;
export type Role = (typeof roles)[number];

export class GraphError extends Error {
  constructor(readonly status: number) {
    super("Graph request failed");
  }
}

export class Graph {
  constructor(private readonly token: () => Promise<string>) {}
  private async request(path: string, method = "GET", body?: unknown) {
    const url = new URL(path.startsWith("/") ? root + path : path);
    // Never forward authorization outside the signed-in mailbox, even on redirects.
    if (!url.href.startsWith(root + "/")) throw new Error("Invalid Graph URL");
    const response = await fetch(url, {
      method,
      cache: "no-store",
      redirect: "error",
      referrerPolicy: "no-referrer",
      credentials: "omit",
      signal: AbortSignal.timeout(30000),
      headers: {
        Authorization: "Bearer " + (await this.token()),
        Prefer: 'IdType="ImmutableId", outlook.body-content-type="text"',
        ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      },
      body: JSON.stringify(body),
    });
    if (!response.ok) throw new GraphError(response.status);
    return response;
  }
  private async get<T>(path: string): Promise<T> {
    return (await this.request(path)).json();
  }
  private async all<T>(path: string) {
    const items: T[] = [];
    while (path) {
      const page = await this.get<Page<T>>(path);
      items.push(...page.value);
      path = page["@odata.nextLink"] ?? "";
    }
    return items;
  }
  async folders() {
    const select = "?$select=id,displayName,unreadItemCount";
    const named: Folder[] = [];
    for (const role of roles) {
      try {
        const folder = await this.get<Folder>("/mailFolders/" + role + select);
        named.push({ ...folder, role });
      } catch (error) {
        if (!(
          error instanceof GraphError &&
          [400, 403, 404].includes(error.status) &&
          role !== "inbox"
        ))
          throw error;
      }
    }
    const all = await this.all<Folder>("/mailFolders" + select);
    return named.concat(
      all.filter((item) => !named.some((f) => f.id === item.id)),
    );
  }
  messages(folder: string, search: string, next?: string) {
    const query = new URLSearchParams({ $select: fields, $top: "30" });
    if (search) query.set("$search", '"' + search.replace(/["\\]/g, " ") + '"');
    else query.set("$orderby", "receivedDateTime desc");
    const base = search ? "" : "/mailFolders/" + quote(folder);
    return this.get<Page<Message>>(next ?? base + "/messages?" + query);
  }
  read(id: string) {
    return this.get<Message>(
      "/messages/" + quote(id) + "?$select=" + fields + ",body,replyTo",
    );
  }
  attachments(id: string) {
    return this.all<Attachment>(
      "/messages/" + quote(id) + "/attachments?$select=id,name,size",
    );
  }
  async download(id: string, file: Attachment) {
    const response = await this.request(
      "/messages/" + quote(id) + "/attachments/" + quote(file.id) + "/$value",
    );
    // Never display active content under this origin.
    const blob = new Blob([await response.arrayBuffer()], {
      type: "application/octet-stream",
    });
    const a = document.createElement("a");
    a.download = file.name.replace(
      /[\\/\u0000-\u001f\u202a-\u202e\u2066-\u2069]/g,
      "_",
    );
    a.href = URL.createObjectURL(blob);
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 60000);
  }
  async prepare(draft: Draft) {
    const message = {
      subject: draft.subject,
      body: { contentType: "Text", content: draft.body },
      toRecipients: draft.to
        .split(",")
        .map((address) => ({ emailAddress: { address: address.trim() } })),
    };
    const created = draft.replyId
      ? await this.request(
          "/messages/" + quote(draft.replyId) + "/createReply",
          "POST",
          { message },
        )
      : await this.request("/messages", "POST", message);
    const { id, isDraft } = await created.json();
    if (!id || isDraft !== true) throw new Error("Draft unavailable");
    for (const { name, contentType, contentBytes } of draft.files) {
      await this.request("/messages/" + quote(id) + "/attachments", "POST", {
        "@odata.type": "#microsoft.graph.fileAttachment",
        name,
        contentType,
        contentBytes,
      });
    }
    return id as string;
  }
  async submit(id: string) {
    const response = await this.request(
      "/messages/" + quote(id) + "/send",
      "POST",
    );
    if (response.status !== 202) throw new GraphError(response.status);
  }
  async confirmed(id: string) {
    const sent = await this.get<Message>(
      "/mailFolders/sentitems/messages/" + quote(id) + "?$select=id,isDraft",
    );
    return sent.id === id && sent.isDraft === false;
  }
}
