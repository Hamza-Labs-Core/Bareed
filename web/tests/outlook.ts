import { once } from "node:events";
import { createServer } from "node:net";
import { expect, test as base, type Page, type Request } from "@playwright/test";

// Interception only sees the first hop of an HTTP redirect. If a request
// escapes the mocks, this loopback proxy rejects it without forwarding.
export const test = base.extend({
  proxy: async ({}, use) => {
    const deny = createServer((socket) => socket.destroy());
    deny.listen(0, "127.0.0.1");
    await once(deny, "listening");
    try {
      const address = deny.address();
      if (!address || typeof address === "string") throw new Error("No test proxy");
      await use({ server: "http://127.0.0.1:" + address.port, bypass: "localhost" });
    } finally {
      deny.close();
    }
  },
});

const clientId = "11111111-1111-4111-8111-111111111111";
const local = "http://localhost:4173";
const authority = "https://login.microsoftonline.com/consumers";
const graph = "https://graph.microsoft.com/v1.0/me";
const users = "https://graph.microsoft.com/v1.0/users";
const encode = (value: unknown) =>
  Buffer.from(JSON.stringify(value)).toString("base64url");
const folders = [
  "inbox",
  "drafts",
  "sentitems",
  "archive",
  "junkemail",
  "deleteditems",
  "outbox",
  "Projects",
];
const recipient = (address: string, name: string) => ({
  emailAddress: { name, address },
});
const message = {
  id: "msg+1=",
  subject: "Trip plans",
  bodyPreview: "See attached",
  isRead: false,
  from: recipient("maya@example.test", "Maya Green"),
  replyTo: [recipient("family@example.test", "Family")],
  toRecipients: [recipient("alex@example.test", "Alex Lee")],
  receivedDateTime: "2026-12-31T19:00:00Z",
  hasAttachments: true,
  body: {
    contentType: "text",
    content: 'Travel notes <img src="https://tracker.invalid/pixel">',
  },
};

// Folder rules hold each number and bracket in a shown folder name in place.
export const held = (name: string, language: "English" | "Arabic") =>
  name
    .replace(/\p{N}+/gu, "\u200e$&\u200e")
    .replace(
      /[()[\]]/g,
      language === "Arabic" ? "\u200f$&\u200f" : "\u200e$&\u200e",
    );

// Route at the context boundary, including identity redirects. No request to a
// non-local origin is ever continued. The browser runs the real production bundle.
export async function outlook(page: Page, configured = true) {
  const state = {
    calls: [] as Request[],
    unexpected: [] as string[],
    auth: new URLSearchParams(),
    settingsGrant: undefined as string | undefined,
    beforeSettingsResponse: undefined as (() => Promise<void>) | undefined,
    onAuthorize: undefined as (() => void) | undefined,
    beforeFolderList: undefined as Promise<void> | undefined,
    holdConsent: false,
    projectName: "Projects",
    archiveName: "archive",
    extraFolders: {} as Record<string, string>,
    // Changes to folders in the root listing only, by ID without "f-".
    listed: {} as Record<string, object>,
    // Folders inside others: ID without "f-" to parent, name and any changes.
    nested: {} as Record<
      string,
      { parent: string; name: string; [key: string]: unknown }
    >,
    // Folders Outlook no longer has, by ID without "f-".
    gone: [] as string[],
    // Replaces the listing inside one folder. A number is a status.
    childAnswers: {} as Record<string, unknown>,
    childPageSize: 100,
    // Holds the answer about one folder, already made, until this resolves.
    holdChildren: {} as Record<string, Promise<void>>,
    // Requests for what is inside a folder: unanswered now, and the most ever.
    childrenWaiting: 0,
    childrenPeak: 0,
    prompts: [] as URLSearchParams[],
    confirmed: true,
    showSentCopy: false,
    failList: false,
    loseSend: false,
    failUpload: false,
    deny: false,
    wrongId: false,
    account: "alex",
    sendStatus: 202,
    missingSent: 0,
    downloadStatus: 200,
    uploadWithoutId: false,
    subject: message.subject,
    replyTo: message.replyTo,
    listStatus: 200,
    throttle: 0,
    retryAfter: "0",
    cycle: false,
    next: "",
    draft: {} as Record<string, unknown>,
    draftRevision: "revision1",
    refreshError: "",
    extraRecipient: false,
    serverRecipients: {} as Record<string, unknown>,
  };
  const inside = (parent: string) =>
    Object.entries(state.nested).filter(([, f]) => f.parent === parent);
  const nestedFolder = (id: string) => {
    const { parent, name, ...change } = state.nested[id];
    return {
      ...folder(id),
      parentFolderId: "f-" + parent,
      displayName: name,
      ...change,
    };
  };
  const folder = (id: string) => ({
    id: "f-" + id,
    parentFolderId: "f-msgfolderroot",
    displayName: id === "archive" ? state.archiveName : id,
    childFolderCount: inside(id).length,
    isHidden: false,
    unreadItemCount: id === "inbox" ? 1 : 0,
  });
  let active = state.account;
  await page.context().route("**/*", async (route) => {
    const request = route.request(),
      url = new URL(request.url()),
      path = url.pathname;
    const json = (data: unknown, status = 200) =>
      route.fulfill({
        json: data,
        status,
        headers: { "access-control-allow-origin": "*" },
      });
    if (url.origin === local) {
      if (path === "/config.json" && configured) return json({ clientId });
      return route.continue();
    }
    const unexpected = () => {
      state.unexpected.push(url.origin + path);
      return route.abort();
    };
    if (url.origin === "https://login.microsoftonline.com") {
      if (path.endsWith("/authorize")) {
        if (url.searchParams.get("redirect_uri") !== local + "/redirect.html" ||
            url.searchParams.get("client_id") !== clientId) return unexpected();
        state.auth = url.searchParams;
        state.prompts.push(state.auth);
        state.onAuthorize?.();
        const callback = new URL("/redirect.html", local);
        const response = new URLSearchParams({
          state: state.auth.get("state")!,
        });
        if (state.deny) response.set("error", "access_denied");
        else response.set("code", "synthetic");
        if (state.auth.get("response_mode") === "query")
          callback.search = response.toString();
        else callback.hash = response.toString();
        // A real document navigation so the separate redirect bridge executes.
        const navigate = "location.replace(" + JSON.stringify(callback.href) + ")";
        return route.fulfill({
          contentType: "text/html",
          body: state.holdConsent
            ? "<button>Continue</button><script>document.querySelector('button').onclick = () => " +
              navigate + "</script>"
            : "<script>" + navigate + "</script>",
        });
      }
      if (path.endsWith("/token")) {
        if (
          state.refreshError &&
          new URLSearchParams(request.postData() ?? "").get("grant_type") ===
            "refresh_token"
        )
          return json(
            { error: state.refreshError, error_description: "synthetic" },
            400,
          );
        const settings = state.auth
          .get("scope")
          ?.split(" ")
          .find((s) => s.startsWith("MailboxSettings."));
        const grant = settings ? state.settingsGrant ?? settings : undefined;
        if (!settings) active = state.account;
        const now = Math.floor(Date.now() / 1000);
        const tid = "9188040d-6c67-4c5b-b112-36a304b66dad";
        const claims = {
          aud: clientId,
          iss: authority + "/v2.0",
          iat: now,
          exp: now + 3600,
          nonce: state.auth.get("nonce"),
          tid,
          oid: state.account,
          sub: state.account,
          name: state.account === "alex" ? "Alex Lee" : "Bea Lee",
          preferred_username: state.account + "@example.test",
        };
        const response = {
          token_type: "Bearer",
          scope: grant ?? "Mail.ReadWrite Mail.Send",
          expires_in: 3600,
          refresh_token: "synthetic-refresh-" + state.account,
          access_token: (grant ?? "synthetic") + "-" + state.account,
          client_info: encode({ uid: state.account, utid: tid }),
          id_token: [encode({ alg: "none" }), encode(claims), "fixture"].join(
            ".",
          ),
        };
        if (settings) await state.beforeSettingsResponse?.();
        return json(response);
      }
      if (path.endsWith("openid-configuration"))
        return json({
          issuer: authority + "/v2.0",
          authorization_endpoint: authority + "/oauth2/v2.0/authorize",
          token_endpoint: authority + "/oauth2/v2.0/token",
          end_session_endpoint: authority + "/oauth2/v2.0/logout",
          jwks_uri: authority + "/discovery/v2.0/keys",
        });
      if (path.endsWith("/discovery/instance"))
        return json({
          tenant_discovery_endpoint:
            authority + "/v2.0/.well-known/openid-configuration",
          metadata: [
            {
              preferred_network: url.host,
              preferred_cache: url.host,
              aliases: [url.host],
            },
          ],
        });
      return unexpected();
    }
    const user = users + "('" + active + "')";
    const slashUser = users + "/" + active;
    const base = [graph, user, slashUser].find((root) =>
      url.href.startsWith(root + "/"),
    );
    if (!base) return unexpected();
    expect(request.headers().authorization).toBe("Bearer synthetic-" + active);
    expect(request.headers().prefer).toContain('IdType="ImmutableId"');
    state.calls.push(request);
    const part = decodeURIComponent(path.slice(new URL(base).pathname.length));
    if (request.method() === "POST") {
      if (part === "/messages" || part === "/messages/msg+1=/createReply") {
        const data = request.postDataJSON();
        state.draft = data.message ?? data;
        return json(
          {
            ...state.draft,
            id: "draft+1=",
            isDraft: true,
            changeKey: state.draftRevision,
          },
          201,
        );
      }
      if (part === "/messages/draft+1=/attachments")
        return state.failUpload
          ? json({}, 413)
          : json(state.uploadWithoutId ? {} : { id: "uploaded" }, 201);
      if (part === "/messages/draft+1=/send") {
        if (state.loseSend) return route.abort();
        return route.fulfill({
          status: state.sendStatus,
          headers: { "access-control-allow-origin": "*" },
        });
      }
      return unexpected();
    }
    if (part === "/messages/draft+1=")
      return json({
        ...state.draft,
        ...(state.extraRecipient ? { ccRecipients: [message.from] } : {}),
        ...state.serverRecipients,
        id: "draft+1=",
        isDraft: true,
        changeKey: state.draftRevision,
      });
    const paged = url.searchParams.has("$skip");
    const continuation = (root: string) =>
      !paged || state.cycle ? root + part + "?$skip=1" : undefined;
    const project = { ...folder("Projects"), displayName: state.projectName };
    if (part === "/mailFolders/f-Projects") return json(project);
    const extras = Object.entries(state.extraFolders).map(([id, displayName]) =>
      ({ ...folder(id), displayName }));
    const extra = extras.find((f) => part === "/mailFolders/" + f.id);
    if (extra) return json(extra);
    if (part === "/mailFolders") {
      if (!paged && state.beforeFolderList) await state.beforeFolderList;
      return json({
        value: paged
          ? [project, ...extras]
          : folders
              .slice(0, -1)
              .map((id) => ({ ...folder(id), ...state.listed[id] })),
        "@odata.nextLink": continuation(user),
      });
    }
    const opened = /^\/mailFolders\/f-([^/]+)\/childFolders$/.exec(part)?.[1];
    if (opened) {
      expect(url.searchParams.get("includeHiddenFolders")).toBe("true");
      state.childrenPeak = Math.max(
        state.childrenPeak,
        ++state.childrenWaiting,
      );
      const held = state.holdChildren[opened];
      const reply = async (data: unknown, status?: number) => {
        if (held) await held;
        // Before the answer leaves, as the page may ask again at once.
        state.childrenWaiting--;
        // The page that asked may be gone.
        return json(data, status).catch((error) => {
          if (!held) throw error;
        });
      };
      const answer = state.childAnswers[opened];
      if (typeof answer === "number") return reply({}, answer);
      if (answer) return reply(answer);
      const start = Number(url.searchParams.get("$skiptoken") ?? 0);
      const end = start + state.childPageSize;
      const list = inside(opened).map(([id]) => nestedFolder(id));
      url.searchParams.set("$skiptoken", String(end));
      const data = {
        value: list.slice(start, end),
        ...(end < list.length ? { "@odata.nextLink": url.href } : {}),
      };
      return reply(data);
    }
    const deep = /^\/mailFolders\/f-([^/]+)$/.exec(part)?.[1];
    if (deep && state.gone.includes(deep)) return json({}, 404);
    if (deep && Object.hasOwn(state.nested, deep))
      return json(nestedFolder(deep));
    if (/^\/mailFolders\/[^/]+$/.test(part))
      return json(folder(part.split("/").pop()!.replace(/^f-/, "")));
    if (part === "/mailFolders/sentitems/messages/draft+1=")
      return state.confirmed && state.missingSent-- <= 0
        ? json({ id: state.wrongId ? "other" : "draft+1=", isDraft: false })
        : json({}, 404);
    if (state.showSentCopy) {
      // Include the hidden recipients even when the client didn't request them.
      const sent = {
        ...message,
        id: "sent-copy",
        parentFolderId: "f-sentitems",
        subject: "Sent itinerary",
        isDraft: false,
        isRead: true,
        hasAttachments: false,
        from: recipient("alex@example.test", "Alex Lee"),
        toRecipients: [recipient("friend@example.test", "Friend")],
        bccRecipients: [recipient("hidden@example.test", "Private copy")],
      };
      if (part === "/mailFolders/sentitems/messages")
        return json({ value: [sent] });
      if (part === "/messages/sent-copy") return json(sent);
    }
    if (part === "/messages/msg+1=") {
      expect(request.headers().prefer).toContain(
        'outlook.body-content-type="text"',
      );
      return json({
        ...message,
        subject: state.subject,
        replyTo: state.replyTo,
      });
    }
    if (part === "/messages/msg+1=/attachments")
      return json({
        "@odata.nextLink": continuation(slashUser),
        value: paged
          ? [
              {
                "@odata.type": "#microsoft.graph.fileAttachment",
                id: "file",
                name: "plan.txt",
                size: 4,
              },
            ]
          : [],
      });
    if (part === "/messages/msg+1=/attachments/file/$value")
      return route.fulfill({
        status: state.downloadStatus,
        body: "plan",
        headers: { "access-control-allow-origin": "*" },
      });
    if (part.endsWith("/messages")) {
      if (state.listStatus !== 200) return json({}, state.listStatus);
      if (state.throttle-- > 0)
        return route.fulfill({
          status: 429,
          headers: {
            "Access-Control-Allow-Origin": "*",
            "Retry-After": state.retryAfter,
            "Access-Control-Expose-Headers": "Retry-After",
          },
        });
      if (state.failList)
        return json({ error: { message: "private diagnostic" } }, 500);
      if (url.searchParams.has("$search"))
        return json({ value: [{ ...message, subject: "Search result" }] });
      const box = /^\/mailFolders\/f-([^/]+)\/messages$/.exec(part)?.[1];
      if (box && state.gone.includes(box)) return json({}, 404);
      if (box && Object.hasOwn(state.nested, box))
        return json({ value: [{ ...message, subject: "Mail in " + box }] });
      if (part.includes("Projects"))
        return json({ value: [{ ...message, subject: "Project notes" }] });
      if (part.includes("inbox")) {
        if (url.searchParams.has("$skip"))
          return json({
            value: [{ ...message, id: "two", subject: "Earlier mail" }],
            "@odata.nextLink": continuation(user),
          });
        return json({
          value: [message],
          "@odata.nextLink": state.next || continuation(user),
        });
      }
      return json({ value: [] });
    }
    return unexpected();
  });
  return state;
}
export async function login(page: Page) {
  await page.goto("/");
  await page.getByRole("button", { name: "Sign in with Microsoft" }).click();
  await expect(page.getByText("Trip plans").first()).toBeVisible({
    timeout: 12000,
  });
}
