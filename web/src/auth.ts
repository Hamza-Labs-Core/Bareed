import {
  BrowserCacheLocation,
  InteractionRequiredAuthError,
  PublicClientApplication,
  type AccountInfo,
} from "@azure/msal-browser";
import { Graph, GraphError } from "./graph";
import { finishAbandonedConsent } from "./ruleAuth";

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
export async function signIn(app: Client) {
  await finishAbandonedConsent(app);
  // A cancelled account selection must not silently reopen the previous mailbox.
  const previous = app.getActiveAccount();
  app.setActiveAccount(null);
  try {
    await app.loginRedirect({ scopes, prompt: "select_account" });
  } catch (error) {
    if (!app.getActiveAccount()) app.setActiveAccount(previous);
    throw error;
  }
}
export function mailbox(app: Client, account: AccountInfo) {
  return new Graph(async () => {
    try {
      const result = await app.acquireTokenSilent({ account, scopes });
      if (result.account?.homeAccountId !== account.homeAccountId)
        throw new GraphError(401);
      return result.accessToken;
    } catch (error) {
      if (error instanceof GraphError) throw error;
      // No Graph request has left the browser. Only an interactive challenge
      // should send the user through sign-in again.
      throw new GraphError(
        error instanceof InteractionRequiredAuthError ? 401 : 0,
      );
    }
  });
}
