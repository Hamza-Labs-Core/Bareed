// Browser counterpart of src/provider/graph.rs. Keep the immutable ID from
// creation through handover, including on every paged request and Sent lookup.
const origin = "https://graph.microsoft.com";
const root = origin + "/v1.0/me";
const quote = (id: string) => {
  if (!validId(id)) throw new Error("Invalid mailbox identifier");
  return encodeURIComponent(id);
};
export function validId(id: unknown): id is string {
  return typeof id === "string" && !!id.trim() && id !== "." && id !== "..";
}
export function normalizeSearch(input: string) {
  return input.replace(/["\\\s]+/g, " ").trim();
}

const wait = (ms: number, signal?: AbortSignal) =>
  new Promise<void>((resolve, reject) => {
    signal?.throwIfAborted();
    const stop = () => {
      clearTimeout(timer);
      reject(signal?.reason);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", stop);
      resolve();
    }, ms);
    signal?.addEventListener("abort", stop, { once: true });
  });
function retryDelay(response: Response) {
  if (![429, 503, 504].includes(response.status)) return null;
  const header = response.headers.get("Retry-After");
  if (!header) return response.status === 429 ? 1000 : null;
  const ms = /^\d+$/.test(header)
    ? Number(header) * 1000
    : Date.parse(header) - Date.now();
  // A longer throttle belongs to a later user attempt. Never retry early.
  return Number.isFinite(ms) && ms <= 5000 ? Math.max(0, ms) : null;
}

/** For a caller that limits what it sends, automatic retries included. */
export interface Attempts {
  // Runs right before each request leaves. Nothing is sent if it throws.
  before: () => void;
  // Ends the wait before a retry. A request on its way still gets its answer.
  signal: AbortSignal;
}
export interface Cursor {
  url: string;
  seen: ReadonlySet<string>;
}
function graphUrl(path: string) {
  const url = new URL(path);
  // Graph can expand /me into either spelling of the user resource.
  if (
    url.origin !== origin ||
    url.username ||
    url.password ||
    url.hash ||
    !/^\/v1\.0\/(?:me|users\/[^/]+|users\('[^'/]+'\))\//i.test(url.pathname)
  )
    throw new Error("Invalid Graph URL");
  return url;
}
const fields =
  "id,parentFolderId,subject,from,toRecipients,bodyPreview,receivedDateTime,isRead,hasAttachments,isDraft";
// What a folder rule compares and verifies. See rule-engine.ts.
const ruleFields =
  "id,changeKey,parentFolderId,subject,from,toRecipients,receivedDateTime,isRead,hasAttachments,isDraft,flag";
export interface Recipient {
  emailAddress: { address: string; name?: string };
}
export interface Message {
  id: string;
  parentFolderId?: string;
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
  parentFolderId?: string;
  displayName: string;
  unreadItemCount: number;
  role?: Role;
  isHidden?: boolean;
  childFolderCount?: number;
  // Set by Bareed on nested folders: the folder whose listing held this one.
  listedIn?: string;
  // Set by Bareed when Outlook described a well-known folder in two ways.
  unclear?: boolean;
  "@odata.type"?: string;
}
const folderSelect =
  "?$select=id,displayName,parentFolderId,unreadItemCount,isHidden,childFolderCount";
export interface Page<T> {
  value: T[];
  "@odata.nextLink"?: string;
}
interface Prepared {
  id: string;
  changeKey: string;
}
export function recipients(to: string) {
  const list = to.split(",").map((address) => address.trim());
  // Use the same validation for pasted, prefilled and recovered addresses.
  for (const address of list) {
    const [local, domain] = address.split("@");
    if (
      !/^[^\s@,]+@[^\s@,]+\.[^\s@,]+$/.test(address) ||
      local.length > 64 ||
      address.length > 254 ||
      local.startsWith(".") ||
      local.endsWith(".") ||
      local.includes("..") ||
      domain.split(".").some((label) => !label || label.length > 63)
    )
      return null;
  }
  return list.map((address) => ({ emailAddress: { address } }));
}
const recipientFields = [
  "toRecipients",
  "ccRecipients",
  "bccRecipients",
] as const;
type Recipients = Record<(typeof recipientFields)[number], Recipient[]>;
const addressKey = (r: Recipient) => r.emailAddress.address.toLowerCase();
// To is required. Blank Cc and Bcc fields are explicit empty lists.
export function draftRecipients(
  draft: Pick<Draft, "to" | "cc" | "bcc">,
): Recipients | "required" | "bccOverlap" {
  const optional = (list: string) => (list.trim() ? recipients(list) : []);
  const toRecipients = recipients(draft.to);
  const ccRecipients = optional(draft.cc);
  const bccRecipients = optional(draft.bcc);
  if (!toRecipients || !ccRecipients || !bccRecipients) return "required";
  const visible = new Set([...toRecipients, ...ccRecipients].map(addressKey));
  if (bccRecipients.some((r) => visible.has(addressKey(r))))
    return "bccOverlap";
  return { toRecipients, ccRecipients, bccRecipients };
}
export interface Draft {
  to: string;
  cc: string;
  bcc: string;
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
  rejected?: Prepared & { edited?: boolean };
}
export const roles = [
  "inbox",
  "sentitems",
  "drafts",
  "archive",
  "deleteditems",
  "junkemail",
  "outbox",
] as const;
export type Role = (typeof roles)[number];
// Graph takes these names, in any case, where it takes a folder ID. So none of
// them is ever an ID. The list is in Microsoft's mailFolder reference.
const wellKnown: readonly string[] = [
  ...roles,
  "clutter",
  "conflicts",
  "conversationhistory",
  "localfailures",
  "msgfolderroot",
  "recoverableitemsdeletions",
  "scheduled",
  "searchfolders",
  "serverfailures",
  "syncissues",
];
export function wellKnownName(id: string) {
  const name = id.toLowerCase();
  return wellKnown.includes(name) ? name : undefined;
}
/**
 * Whether Outlook could have sent this as a folder's ID. A well-known name in
 * an answer means it didn't identify the folder. IDs in an imported file are
 * not Outlook's. They may be such names, or anything else.
 */
export function isFolderId(id: unknown): id is string {
  return (
    validId(id) && /^[A-Za-z0-9_+/-]+={0,2}$/.test(id) && !wellKnownName(id)
  );
}

// Graph leaves the type out where a folder is an ordinary one.
const folderType = (f: Folder) =>
  f["@odata.type"] ?? "#microsoft.graph.mailFolder";
/** Whether two answers describe one folder in the same way. */
export const sameFolder = (a: Folder, b: Folder) =>
  a.id === b.id &&
  a.displayName === b.displayName &&
  a.parentFolderId === b.parentFolderId &&
  a.isHidden === b.isHidden &&
  folderType(a) === folderType(b);

export class GraphError extends Error {
  constructor(readonly status: number) {
    super("Graph request failed");
  }
}

export class Graph {
  constructor(private readonly token: () => Promise<string>) {}
  protected async request(
    path: string,
    method = "GET",
    body?: unknown,
    attempts?: Attempts,
  ) {
    const url = graphUrl(path.startsWith("/") ? root + path : path);
    const token = await this.token();
    const sendRequest = () => {
      attempts?.before();
      return fetch(url, {
        method,
        cache: "no-store",
        redirect: "error",
        referrerPolicy: "no-referrer",
        credentials: "omit",
        signal: AbortSignal.timeout(30000),
        headers: {
          Authorization: "Bearer " + token,
          Prefer: 'IdType="ImmutableId", outlook.body-content-type="text"',
          ...(body === undefined ? {} : { "Content-Type": "application/json" }),
        },
        body: JSON.stringify(body),
      });
    };
    let response = await sendRequest();
    const delay = method === "GET" ? retryDelay(response) : null;
    if (delay !== null) {
      await response.body?.cancel();
      await wait(delay, attempts?.signal);
      response = await sendRequest();
    }
    if (!response.ok) throw new GraphError(response.status);
    return response;
  }
  private async get<T>(path: string, attempts?: Attempts): Promise<T> {
    return (await this.request(path, "GET", undefined, attempts)).json();
  }
  private async page<T>(path: string, cursor?: Cursor, attempts?: Attempts) {
    // Preserve the opaque query and keep history local to this traversal.
    // Copy it so retrying a failed page doesn't count as a cycle.
    const url = graphUrl(cursor ? cursor.url : root + path);
    const seen = new Set(cursor?.seen);
    if (seen.has(url.href) || seen.size >= 1000)
      throw new Error("Invalid Graph pagination");
    seen.add(url.href);
    const page = await this.get<Page<T>>(url.href, attempts);
    const next = page["@odata.nextLink"];
    if (next && seen.has(next)) throw new Error("Repeated Graph page");
    return { value: page.value, next: next ? { url: next, seen } : undefined };
  }
  private async all<T>(path: string) {
    const items: T[] = [];
    let cursor: Cursor | undefined;
    do {
      const page = await this.page<T>(path, cursor);
      items.push(...page.value);
      cursor = page.next;
    } while (cursor);
    return items;
  }
  ruleFolder(id: string) {
    return this.get<Folder>(
      "/mailFolders/" + quote(id) + "?$select=id,displayName,parentFolderId,isHidden",
    );
  }
  async folders(requireUniqueListing = false) {
    const named: Folder[] = [];
    for (const role of roles) {
      try {
        const folder = await this.get<Folder>("/mailFolders/" + role + folderSelect);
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
    const all = await this.all<Folder>("/mailFolders" + folderSelect);
    // The sidebar merges well-known lookups with root pages. Rules must not
    // lose a duplicate or conflicting identity that way, so mark it.
    for (const f of named) {
      const listed = all.filter((item) => item.id === f.id);
      if (listed.length > 1 || listed.some((item) => !sameFolder(item, f)))
        f.unclear = true;
    }
    if (requireUniqueListing && (
      new Set(all.map((f) => f.id)).size !== all.length ||
      named.some((f) => f.unclear)
    )) return [];
    return named.concat(
      all.filter((item) => !named.some((f) => f.id === item.id)),
    );
  }
  /** One page of the folders directly inside another, hidden ones included. */
  childFolders(id: string, cursor?: Cursor, attempts?: Attempts) {
    return this.page<unknown>(
      "/mailFolders/" + quote(id) + "/childFolders" + folderSelect +
        "&$top=100&includeHiddenFolders=true",
      cursor,
      attempts,
    );
  }
  messages(folder: string, search: string, cursor?: Cursor) {
    const query = new URLSearchParams({ $select: fields, $top: "30" });
    if (search) query.set("$search", '"' + search + '"');
    else query.set("$orderby", "receivedDateTime desc");
    const base = search ? "" : "/mailFolders/" + quote(folder);
    return this.page<Message>(base + "/messages?" + query, cursor);
  }
  scan(folder: string, cursor?: Cursor) {
    const query = new URLSearchParams({
      $select: ruleFields,
      $top: "50",
      $orderby: "receivedDateTime desc",
    });
    return this.page<unknown>(
      "/mailFolders/" + quote(folder) + "/messages?" + query,
      cursor,
    );
  }
  /** One folder by its ID or well-known name. */
  folder(name: string) {
    return this.get<unknown>("/mailFolders/" + quote(name) + folderSelect);
  }
  inspect(id: string) {
    return this.get<unknown>(
      "/messages/" + quote(id) + "?$select=" + ruleFields,
    );
  }
  // request() retries only GET. Callers verify the message these return.
  async update(
    id: string,
    changes: { isRead?: boolean; flag?: { flagStatus: string } },
  ): Promise<unknown> {
    const response = await this.request(
      "/messages/" + quote(id),
      "PATCH",
      changes,
    );
    if (response.status !== 200) throw new Error("Unexpected update response");
    return response.json();
  }
  async move(id: string, destinationId: string): Promise<unknown> {
    const response = await this.request(
      "/messages/" + quote(id) + "/move",
      "POST",
      { destinationId },
    );
    if (response.status !== 201) throw new Error("Unexpected move response");
    return response.json();
  }
  async read(id: string) {
    const message = await this.get<Message>(
      "/messages/" + quote(id) + "?$select=" + fields + ",body,replyTo",
    );
    if (message.id !== id) throw new Error("Unexpected message");
    return message;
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
  private async inspectDraft(
    id: string,
    expected: Recipients,
  ): Promise<Prepared> {
    // Re-read after uploads because adding an attachment can change the revision.
    // To, Cc and Bcc must each match the composer. An address that moved to
    // another field could expose a hidden recipient. A missing list is unknown.
    const current = await this.get<
      Message & { changeKey: string } & Partial<Recipients>
    >(
      "/messages/" +
        quote(id) +
        "?$select=id,isDraft,changeKey,toRecipients,ccRecipients,bccRecipients",
    );
    const addresses = (list: Recipient[]) =>
      JSON.stringify(list.map(addressKey).sort());
    if (
      current.id !== id ||
      current.isDraft !== true ||
      !validId(current.changeKey) ||
      recipientFields.some((field) => {
        const actual = current[field];
        return !actual || addresses(actual) !== addresses(expected[field]);
      })
    )
      throw new Error("Unexpected Outlook draft");
    return { id, changeKey: current.changeKey };
  }
  async prepare(draft: Draft) {
    const expected = draftRecipients(draft);
    if (typeof expected === "string") throw new Error("Invalid recipients");
    if (draft.rejected && !draft.rejected.edited) {
      const current = await this.inspectDraft(draft.rejected.id, expected);
      if (current.changeKey !== draft.rejected.changeKey)
        throw new Error("Outlook draft changed");
      return current;
    }
    const message = {
      subject: draft.subject,
      body: { contentType: "Text", content: draft.body },
      ...expected,
    };
    const created = draft.replyId
      ? await this.request(
          "/messages/" + quote(draft.replyId) + "/createReply",
          "POST",
          { message },
        )
      : await this.request("/messages", "POST", message);
    const { id, isDraft } = await created.json();
    if (created.status !== 201 || !validId(id) || isDraft !== true)
      throw new Error("Draft unavailable");
    for (const { name, contentType, contentBytes } of draft.files) {
      const upload = await this.request(
        "/messages/" + quote(id) + "/attachments",
        "POST",
        {
          "@odata.type": "#microsoft.graph.fileAttachment",
          name,
          contentType,
          contentBytes,
        },
      );
      if (upload.status !== 201 || !validId((await upload.json()).id))
        throw new Error("Attachment unavailable");
    }
    return this.inspectDraft(id, expected);
  }
  async submit(id: string) {
    const response = await this.request(
      "/messages/" + quote(id) + "/send",
      "POST",
    );
    if (response.status !== 202) throw new GraphError(response.status);
  }
  async confirmed(id: string, poll = false) {
    for (const delay of poll ? [0, 300, 700, 1500] : [0]) {
      if (delay) await wait(delay);
      try {
        const sent = await this.get<Message>(
          "/mailFolders/sentitems/messages/" +
            quote(id) +
            "?$select=id,isDraft",
        );
        return sent.id === id && sent.isDraft === false;
      } catch (error) {
        if (!(error instanceof GraphError && error.status === 404)) throw error;
      }
    }
    return false;
  }
}
