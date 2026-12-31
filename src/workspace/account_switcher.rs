//! The account switcher: what its list shows of each mailbox, the way from one
//! mailbox to another, and the short cut into account setup.
//!
//! Its events go to the log file. They name places, counts and kinds from fixed lists,
//! and nothing that tells whose mailbox it is.
use super::*;
use crate::AccountItem;
use std::time::Instant;

/// `AccountItem::sync_kind`.
const IDLE: i32 = 0;
const SYNCING: i32 = 1;
const OFFLINE: i32 = 2;
const FAILED: i32 = 3;

/// The short name of an account's provider. [`provider_label`] has the long one.
pub(super) fn account_provider_tag(a: &Account) -> &'static str {
    match a.provider.as_str() {
        "outlook" => return "Outlook",
        "proton" | "proton-native" => return "Proton",
        "google" => return "Gmail",
        "local" => return crate::i18n::tr("Local"),
        _ if a.gmail => return "Gmail",
        _ => {}
    }
    let domain = a.email.rsplit_once('@').map_or("", |(_, domain)| domain);
    match domain.trim().to_ascii_lowercase().as_str() {
        "gmail.com" | "googlemail.com" => "Gmail",
        "fastmail.com" | "fastmail.fm" => "Fastmail",
        "icloud.com" | "me.com" | "mac.com" => "iCloud",
        _ => "IMAP",
    }
}

/// The same for the log: never a word of the user's, and in no language.
fn provider_kind(a: &Account) -> &'static str {
    match a.provider.as_str() {
        "outlook" => "outlook",
        "proton" | "proton-native" => "proton",
        "google" => "gmail",
        "local" => "local",
        _ if a.gmail => "gmail",
        _ => "imap",
    }
}

/// Where a pick of a mailbox came from: the list closes only after it.
pub(super) fn picked_in(ui: &Desktop) -> &'static str {
    if ui.get_switcher_open() {
        "switcher"
    } else {
        "sidebar"
    }
}

impl Workspace {
    /// One mailbox as the switcher lists it. The reason of a failed sync stays out.
    fn account_item(&self, a: &Account) -> AccountItem {
        let named = |name: &str| {
            let name = crate::bidi::safe_identity(name.trim());
            (!name.is_empty()).then_some(name)
        };
        let email = crate::bidi::safe_address(&a.email);
        let name = a
            .mailboxes
            .labels
            .get(&a.id)
            .and_then(|label| named(label))
            .or_else(|| named(&a.sender_name));
        let bare = |s: &str| crate::bidi::strip_bidi_controls(s);
        let initials = avatar::initials(&bare(name.as_deref().unwrap_or("")), &bare(&a.email));
        let unread = a
            .folders
            .iter()
            .find(|f| f.2 == "inbox")
            .and_then(|f| a.folder_unread.get(&f.0))
            .copied()
            .unwrap_or(0);
        AccountItem {
            display_name: name.unwrap_or_else(|| email.clone()).into(),
            email: email.into(),
            initials: if initials == "?" {
                "@".into()
            } else {
                initials.into()
            },
            provider_tag: account_provider_tag(a).into(),
            unread: unread.min(i32::MAX as u64) as i32,
            accent: account_accent(&a.id),
            sync_kind: if self.is_syncing(&a.id) {
                SYNCING
            } else {
                match self.sync_note.get(&a.id) {
                    Some(SyncNote::Offline) => OFFLINE,
                    Some(SyncNote::Failed(_)) => FAILED,
                    Some(SyncNote::Synced(_) | SyncNote::Canceled) | None => IDLE,
                }
            },
        }
    }

    /// Brings the switcher's list up to date, and leaves it alone when nothing changed.
    pub(super) fn show_account_items(&self, ui: &Desktop) {
        let items: Vec<AccountItem> = self.accounts.iter().map(|a| self.account_item(a)).collect();
        if ui.get_accounts_meta().iter().eq(items.iter().cloned()) {
            return;
        }
        tracing::trace!(
            event = "mailbox.switcher.items",
            account_count = items.len(),
            syncing = items.iter().filter(|i| i.sync_kind == SYNCING).count(),
            "Refreshing the account switcher"
        );
        ui.set_accounts_meta(model(items));
    }

    /// `source` is one of the window's own words; anything else is left out of the log.
    pub fn switcher_opened(&self, source: &str) {
        let source = match source {
            "pointer" => "pointer",
            "folders" => "folders",
            "shortcut" => "shortcut",
            _ => "other",
        };
        tracing::info!(
            event = "mailbox.switcher.open",
            source,
            account_count = self.accounts.len(),
            "Opened the account switcher"
        );
    }

    /// Shows the inbox of account `i`. `source` is for the log.
    pub(super) fn switch_account_from(
        &mut self,
        i: usize,
        source: &'static str,
        ui: &Desktop,
    ) -> Result<()> {
        if i >= self.accounts.len() {
            return Ok(());
        }
        self.switch_view(i, false, source, ui)
    }

    /// Shows the inbox of account `i`, or all of them while `i` stays the account.
    pub(super) fn switch_view(
        &mut self,
        i: usize,
        combined: bool,
        source: &'static str,
        ui: &Desktop,
    ) -> Result<()> {
        let started = Instant::now();
        let (previous, was_combined) = (self.account, ui.get_combined_inbox());
        self.account = i;
        self.folder = self.home_inbox().unwrap_or_default();
        let done = self.navigate_mail_view("Mail", combined, ui);
        tracing::info!(
            event = "mailbox.switch",
            source,
            previous_index = previous,
            selected_index = i,
            account_count = self.accounts.len(),
            was_combined,
            combined = ui.get_combined_inbox(),
            provider_kind = provider_kind(self.current()),
            ok = done.is_ok(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Switched mailbox"
        );
        done
    }

    /// Goes straight to the setup form of a provider the switcher offers. Outlook signs in
    /// in the browser: its job comes back, over a form that shows how that goes, can stop
    /// it, and takes an address when it fails.
    pub fn add_account_provider(&mut self, provider: &str, ui: &Desktop) -> Result<Option<Value>> {
        let provider = match provider {
            "gmail" => "gmail",
            "outlook" => "outlook",
            "proton" => "proton",
            "fastmail" => "fastmail",
            "icloud" => "icloud",
            "imap" => "imap",
            _ => {
                tracing::debug!(
                    event = "mailbox.switcher.add_provider",
                    provider_kind = "unknown",
                    "Ignoring an unknown provider"
                );
                return Ok(None);
            }
        };
        tracing::info!(
            event = "mailbox.switcher.add_provider",
            provider_kind = provider,
            account_count = self.accounts.len(),
            "Adding an account from the switcher"
        );
        // The address typed in an earlier setup is not for this one.
        self.setup_email.clear();
        match provider {
            "gmail" => self.google_setup(ui),
            "proton" => self.proton_form(true, ui),
            "outlook" => {
                self.address_form(ui);
                return Ok(Some(
                    json!({"op":"account","body":{"provider":"outlook","loginHint":""}}),
                ));
            }
            "fastmail" | "icloud" => {
                let domain = if provider == "icloud" {
                    "icloud.com"
                } else {
                    "fastmail.com"
                };
                if let Preset::Imap(settings) = preset(domain) {
                    self.setup_form("IMAP / SMTP", &settings, false, ui);
                }
            }
            _ => self.setup_form("IMAP / SMTP", &json!({}), true, ui),
        }
        Ok(None)
    }
}
