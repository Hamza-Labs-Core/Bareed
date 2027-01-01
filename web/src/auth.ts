import {
  BrowserCacheLocation,
  PublicClientApplication,
  type AccountInfo,
} from "@azure/msal-browser";
import { Graph, GraphError } from "./graph";

const scopes = ["Mail.ReadWrite", "Mail.Send"];

export async function initialize() {
  const response = await fetch("/config.json", {
    cache: "no-store",
    redirect: "error",
  });
  if (!response.ok) return null;
  const config = await response.json().catch(() => null);
  const clientId = config?.clientId;
  if (
    typeof clientId !== "string" ||
    !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(clientId)
  )
    return null;
  const app = new PublicClientApplication({
    auth: {
      clientId,
      authority: "https://login.microsoftonline.com/consumers",
      redirectUri: location.origin + "/redirect.html",
    },
    cache: { cacheLocation: BrowserCacheLocation.SessionStorage },
  });
  await app.initialize();
  return app;
}
export type Client = PublicClientApplication;
export function signIn(app: Client) {
  return app.loginRedirect({ scopes, prompt: "select_account" });
}
export function mailbox(app: Client, account: AccountInfo) {
  return new Graph(async () => {
    try {
      const result = await app.acquireTokenSilent({ account, scopes });
      return result.accessToken;
    } catch {
      throw new GraphError(401);
    }
  });
}
