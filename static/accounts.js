import {
  $,
  act,
  api,
  area,
  base,
  choices,
  click,
  close,
  dialog,
  esc,
  field,
  input,
  notify,
  select,
  state,
  submit,
} from "./ui.js";

export async function accounts(switchAccount) {
  const all = await api("/api/accounts");
  state.accounts = all;
  const a = all.find((x) => x.id === state.account.id);
  dialog(
    "Accounts and sync",
    field(
      "Mailbox",
      select(
        "switchAccount",
        all.map((x) => [x.id, x.email]),
        a.id,
      ),
    ) +
      "<p>" +
      esc(
        a.provider === "sample"
          ? "Sample messages stay on this computer."
          : a.status,
      ) +
      "</p>" +
      (a.provider !== "sample"
        ? "<p>" +
          a.pending +
          " changes waiting · " +
          (a.paused ? "Working offline" : "Automatic sync enabled") +
          "</p>" +
          '<div class="actions">' +
          act("syncNow", "Sync now") +
          act("offline", a.paused ? "Go online" : "Work offline") +
          "</div>"
        : "") +
      '<div class="actions">' +
      act("createFolder", "Create folder") +
      (a.provider === "outlook"
        ? '<a href="https://outlook.live.com/mail/" target="_blank" rel="noreferrer">Open Outlook.com ↗</a>'
        : "") +
      "</div>" +
      '<h3>Add an account</h3><div class="actions">' +
      act("addOutlook", "Outlook.com") +
      act("addProton", "Proton Mail") +
      act("addGmail", "Gmail") +
      act("addImap", "IMAP / SMTP") +
      "</div>",
  );
  $("[name=switchAccount]").onchange = async (e) => {
    close();
    await switchAccount(e.target.value);
  };
  click("#syncNow", async () => {
    await api(base() + "/sync", {});
    notify("Sync requested.");
  });
  click("#offline", async () => {
    await api(base() + "/sync", { paused: !a.paused });
    await switchAccount(a.id);
    await accounts(switchAccount);
  });
  click("#addOutlook", () => setup("outlook", switchAccount));
  click("#addProton", () => setup("proton", switchAccount));
  click("#addImap", () => setup("imap", switchAccount));
  click("#addGmail", () => setup("gmail", switchAccount));
  click("#createFolder", () => {
    dialog(
      "Create folder",
      '<form id="folderForm">' +
        field("Folder name", input("name", "", "text", true)) +
        '<button class="send-btn">Create</button></form>',
    );
    submit($("#folderForm"), async (d) => {
      await api(base() + "/folders", d);
      close();
      await switchAccount(a.id);
      notify("Folder created.");
    });
  });
}
function setup(kind, switchAccount) {
  let form = "";
  if (kind === "outlook") {
    form =
      "<p>Use a Microsoft app registration that accepts personal accounts. Add <code>http://localhost:8765/auth/callback</code> as a Mobile and desktop redirect URI.</p>" +
      field("Application (client) ID", input("clientId", "", "text", true));
  } else {
    const proton = kind === "proton",
      gmail = kind === "gmail";
    form =
      (proton
        ? "<p>Use the account details from Proton Mail Bridge. Keep Bridge running for sync and sending.</p>"
        : "") +
      field("Email address", input("email", "", "email", true)) +
      field("Login username", input("username", "", "text", true)) +
      (proton
        ? ""
        : field(
            "Authentication",
            select(
              "auth",
              [
                ["password", "App password"],
                ["oauth", "OAuth 2.0"],
              ],
              gmail ? "oauth" : "password",
            ),
          )) +
      '<div id="passwordFields">' +
      field(
        proton ? "Bridge password" : "App password or mailbox password",
        input("password", "", "password", true),
      ) +
      "</div>";
    if (!proton)
      form +=
        '<div id="oauthFields" hidden><p>Register a desktop OAuth application with the provider. Use <code>http://localhost:8765/auth/imap</code> for the redirect.</p>' +
        field("OAuth client ID", input("clientId")) +
        field(
          "Client secret (if issued)",
          input("clientSecret", "", "password"),
        ) +
        field(
          "Authorization URL",
          input(
            "authorizeUrl",
            gmail ? "https://accounts.google.com/o/oauth2/v2/auth" : "",
            "url",
          ),
        ) +
        field(
          "Token URL",
          input(
            "tokenUrl",
            gmail ? "https://oauth2.googleapis.com/token" : "",
            "url",
          ),
        ) +
        field(
          "IMAP / SMTP scopes",
          input("scope", gmail ? "https://mail.google.com/" : ""),
        ) +
        "</div>";
    for (const protocol of ["imap", "smtp"]) {
      form +=
        '<div class="connection-fields">' +
        field(
          protocol.toUpperCase() + " host",
          input(
            protocol + "Host",
            proton ? "127.0.0.1" : gmail ? protocol + ".gmail.com" : "",
            "text",
            true,
          ),
        ) +
        field(
          "Port",
          input(
            protocol + "Port",
            proton
              ? protocol === "imap"
                ? 1143
                : 1025
              : protocol === "imap"
                ? 993
                : 587,
            "number",
            true,
          ),
        ) +
        field(
          "Security",
          select(
            protocol + "Tls",
            ["TLS", "STARTTLS"],
            proton || protocol === "smtp" ? "STARTTLS" : "TLS",
          ),
        ) +
        "</div>";
    }
    if (proton)
      form +=
        field(
          "Public Bridge certificate (.pem or .crt)",
          '<input type="file" name="cert" accept=".pem,.crt,.cer" required>',
        ) +
        "<p>Export the public certificate from Bridge settings. Keep the private key in Bridge.</p>";
    if (kind === "imap")
      form +=
        '<label class="check"><input type="checkbox" name="saveSent"> Save an IMAP Sent copy (for providers that do not save one automatically)</label>';
  }
  dialog(
    "Connect " +
      {
        proton: "Proton Mail Bridge",
        imap: "IMAP / SMTP",
        gmail: "Gmail",
        outlook: "Outlook.com",
      }[kind],
    '<form id="setup">' +
      form +
      '<div class="actions"><button class="send-btn">Connect</button></div></form>',
  );
  if ($("[name=auth]")) {
    const configure = () => {
      const oauth = $("[name=auth]").value === "oauth";
      $("#passwordFields").hidden = oauth;
      $("[name=password]").disabled = oauth;
      $("#oauthFields").hidden = !oauth;
      for (const key of ["clientId", "authorizeUrl", "tokenUrl", "scope"])
        $("[name=" + key + "]").required = oauth;
    };
    $("[name=auth]").onchange = configure;
    configure();
  }
  submit($("#setup"), async (d) => {
    if (d.cert) {
      d.certificate = await d.cert.text();
      delete d.cert;
    }
    d.saveSent = Boolean(d.saveSent);
    const r = await api("/api/accounts", {
      ...d,
      provider: kind === "gmail" ? "imap" : kind,
    });
    if (r.url) {
      location.assign(r.url);
      return;
    }
    close();
    await switchAccount(r.id);
    notify("Account connected.");
  });
}
