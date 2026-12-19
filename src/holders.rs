//! Who is still using the mailbox. Every background part that keeps the
//! store open while it works marks itself here, so an update that waits for
//! the mailbox to close can say what it is waiting for.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// A background part of Bareed that can keep the mailbox open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    AccountSync,
    ServerRules,
    CategoryRename,
    BackgroundTask,
    AvatarLoader,
    Autocomplete,
    SenderLogos,
    MailReader,
    SearchIndex,
    Reminders,
    Settings,
}

impl Holder {
    /// What the update is waiting for, in the active language.
    pub fn waiting_text(self) -> &'static str {
        use crate::i18n::tr;
        match self {
            Holder::AccountSync => tr("Waiting for account sync"),
            Holder::ServerRules => tr("Waiting for server rules"),
            Holder::CategoryRename => tr("Waiting for a category rename"),
            Holder::BackgroundTask => tr("Waiting for a background task"),
            Holder::AvatarLoader => tr("Waiting for the avatar loader"),
            Holder::Autocomplete => tr("Waiting for recipient suggestions"),
            Holder::SenderLogos => tr("Waiting for sender logos"),
            Holder::MailReader => tr("Waiting for the message reader"),
            Holder::SearchIndex => tr("Waiting for search indexing"),
            Holder::Reminders => tr("Waiting for reminders"),
            Holder::Settings => tr("Waiting for settings to save"),
        }
    }
}

type Counts = Arc<Mutex<BTreeMap<Holder, usize>>>;

/// The parts using one store right now.
#[derive(Default)]
pub struct Holders(Counts);

impl Holders {
    /// Marks `holder` as using the store until the returned mark is dropped.
    pub fn hold(&self, holder: Holder) -> Hold {
        *self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(holder)
            .or_default() += 1;
        Hold {
            counts: self.0.clone(),
            holder,
        }
    }

    /// The parts using the store, most important first, each named once.
    pub fn live(&self) -> Vec<Holder> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(h, _)| *h)
            .collect()
    }
}

/// One use of the store; see [`Holders::hold`].
#[must_use]
pub struct Hold {
    counts: Counts,
    holder: Holder,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = counts.get_mut(&self.holder) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                counts.remove(&self.holder);
            }
        }
    }
}

/// The failure text for an update still waiting after it stopped the
/// background parts: names them, or counts the store handles if none did.
pub fn waiting_reason(live: &[Holder], handles: usize) -> String {
    if live.is_empty() {
        return crate::i18n::tr1("Waiting for {} background tasks", &handles);
    }
    live.iter()
        .map(|h| h.waiting_text())
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_count_and_name_the_parts_in_use() {
        let holders = Holders::default();
        let a = holders.hold(Holder::Autocomplete);
        let b = holders.hold(Holder::AvatarLoader);
        let c = holders.hold(Holder::AvatarLoader);
        assert_eq!(holders.live(), [Holder::AvatarLoader, Holder::Autocomplete]);
        drop(b);
        assert_eq!(holders.live(), [Holder::AvatarLoader, Holder::Autocomplete]);
        drop(c);
        assert_eq!(holders.live(), [Holder::Autocomplete]);
        assert_eq!(
            waiting_reason(&holders.live(), 1),
            "Waiting for recipient suggestions"
        );
        drop(a);
        assert!(holders.live().is_empty());
        assert_eq!(waiting_reason(&[], 2), "Waiting for 2 background tasks");
    }

    #[test]
    fn every_name_is_translated_to_arabic() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        for holder in [
            Holder::AccountSync,
            Holder::ServerRules,
            Holder::CategoryRename,
            Holder::BackgroundTask,
            Holder::AvatarLoader,
            Holder::Autocomplete,
            Holder::SenderLogos,
            Holder::MailReader,
            Holder::SearchIndex,
            Holder::Reminders,
            Holder::Settings,
        ] {
            let text = holder.waiting_text();
            assert!(!text.is_ascii(), "{holder:?} has no Arabic text: {text}");
        }
    }
}
