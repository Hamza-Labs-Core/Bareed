import {
  BrowserAuthErrorCodes,
  BrowserCacheLocation,
  EventType,
  PublicClientApplication,
  type AccountInfo,
  type AuthenticationResult,
  type PopupEvent,
} from "@azure/msal-browser";
import type { Client } from "./auth";
import { GraphError } from "./graph";

export const readScope = "MailboxSettings.Read";
export const manageScope = "MailboxSettings.ReadWrite";
const consentTimeout = 5 * 60_000;

// Each attempt has a private token cache. Even a late response for the
// wrong account cannot populate, replace or clear anyone's mail cache.
export async function prepareRules(client: Client) {
  const { clientId, authority, redirectUri } = client.getConfiguration().auth;
  const popup = new PublicClientApplication({
    auth: { clientId, authority, redirectUri },
    cache: { cacheLocation: BrowserCacheLocation.MemoryStorage },
    system: { popupBridgeTimeout: consentTimeout },
  });
  await popup.initialize();
  return popup;
}

// MSAL shares its temporary interaction marker even with memory caches.
// Only a popup that actually acquired that marker can authorize recovery.
const pending = new WeakMap<Client, { popup: Client; signal: AbortSignal }>();
// A retry can replace the current owner while an older token exchange
// still has MSAL cleanup to run. Keep track until each promise settles.
const cancelled = new WeakMap<Client, Set<string>>();
const popupMarker = "bareed.rules.popup";

export function hasUnsettledConsent(client: Client) {
  return !!cancelled.get(client)?.size;
}

function missingRedirect(error: unknown) {
  return error instanceof Error && "errorCode" in error &&
    error.errorCode === BrowserAuthErrorCodes.noTokenRequestCacheError;
}

export async function finishRedirect(client: Client) {
  const interrupted = sessionStorage.getItem(popupMarker) !== null;
  sessionStorage.removeItem(popupMarker);
  try {
    return await client.handleRedirectPromise();
  } catch (error) {
    // MSAL clears an abandoned popup marker before raising this error.
    // Real mail redirects clear the active account before leaving the page.
    if (interrupted && missingRedirect(error) && client.getActiveAccount()) return null;
    throw error;
  }
}

export async function finishAbandonedConsent(client: Client) {
  const owner = pending.get(client);
  if (!owner) return;
  if (!owner.signal.aborted) throw new GraphError(401);
  // Redirects have no popup override option. Run normal MSAL recovery
  // once on the abandoned attempt, before starting a fresh mail redirect.
  pending.delete(client);
  sessionStorage.removeItem(popupMarker);
  try {
    await owner.popup.handleRedirectPromise();
  } catch (error) {
    if (!missingRedirect(error)) throw error;
  }
}

// Only called directly from a permission button. A popup keeps the entire
// mailbox (including unsaved drafts) mounted and out of redirect handling.
export async function allowRules(
  client: Client,
  popup: Client,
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
  const correlationId = crypto.randomUUID();
  const expires = Date.now() + consentTimeout;
  const request = { account, scopes: [scope] };
  const previous = pending.get(client);
  if (previous && !previous.signal.aborted) throw denied;
  // Reserve the recovery flag before MSAL starts. If the draft has used
  // the tab's quota, fail here rather than throwing from an MSAL event.
  sessionStorage.setItem(popupMarker, "1");
  let win: Window | undefined;
  const close = () => {
    const attempts = cancelled.get(client) ?? new Set<string>();
    attempts.add(correlationId);
    cancelled.set(client, attempts);
    win?.close();
  };
  const callback = popup.addEventCallback((event) => {
    if (event.correlationId !== correlationId) return;
    if (event.eventType === EventType.ACQUIRE_TOKEN_START)
      pending.set(client, { popup, signal });
    if (event.eventType === EventType.POPUP_OPENED) {
      win = (event.payload as PopupEvent).popupWindow;
      if (signal.aborted) close();
    }
  });
  signal.addEventListener("abort", close, { once: true });
  try {
    const response = await popup.acquireTokenPopup({
      ...request, state, correlationId, prompt: "consent",
      overrideInteractionInProgress: previous?.signal.aborted === true,
    });
    if (response.state !== state || Date.now() >= expires) throw denied;
    checked(response);
  } finally {
    cancelled.get(client)?.delete(correlationId);
    if (pending.get(client)?.popup === popup) pending.delete(client);
    if (!pending.has(client)) sessionStorage.removeItem(popupMarker);
    if (callback) popup.removeEventCallback(callback);
    signal.removeEventListener("abort", close);
  }

  // This capability lives only as long as the open dialog. Neither expiry
  // nor a Graph error can start another popup or resume a pending operation.
  return async () => {
    if (!current()) throw denied;
    try {
      return checked(await popup.acquireTokenSilent(request));
    } catch {
      throw denied;
    }
  };
}
