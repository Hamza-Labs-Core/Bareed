import type { AccountInfo, AuthenticationResult } from "@azure/msal-browser";
import type { Client } from "./auth";
import { GraphError } from "./graph";

export const readScope = "MailboxSettings.Read";
export const manageScope = "MailboxSettings.ReadWrite";

// Only called directly from a permission button. A popup keeps the entire
// mailbox (including unsaved drafts) mounted and out of redirect handling.
export async function allowRules(
  client: Client,
  account: AccountInfo,
  scope: typeof readScope | typeof manageScope,
  signal: AbortSignal,
) {
  const current = () =>
    !signal.aborted &&
    client.getActiveAccount()?.homeAccountId === account.homeAccountId;
  const denied = new GraphError(403);
  function checked(result: AuthenticationResult) {
    if (
      !current() ||
      result.account?.homeAccountId !== account.homeAccountId ||
      !result.scopes.some((s) =>
        s.replace(/^https:\/\/graph\.microsoft\.com\//i, "").toLowerCase() === scope.toLowerCase()
      ) ||
      !result.accessToken ||
      !result.expiresOn ||
      !(result.expiresOn.getTime() > Date.now())
    )
      throw denied;
    return result.accessToken;
  }

  if (!current()) throw denied;
  const state = crypto.randomUUID();
  const expires = Date.now() + 5 * 60_000;
  const request = { account, scopes: [scope] };
  const response = await client.acquireTokenPopup({
    ...request,
    state,
    prompt: "consent",
  });
  if (response.state !== state || Date.now() >= expires) throw denied;
  checked(response);

  // This capability lives only as long as the open dialog. Neither expiry
  // nor a Graph error can start another popup or resume a pending operation.
  return async () => {
    if (!current()) throw denied;
    try {
      return checked(await client.acquireTokenSilent(request));
    } catch {
      throw denied;
    }
  };
}
