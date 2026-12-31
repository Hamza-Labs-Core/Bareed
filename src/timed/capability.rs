//! What pin and snooze do on other devices, said when they are used.
use crate::store::Store;

/// Where a mark is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// The mail server has it, for every Bareed that opens the mailbox.
    Server,
    /// Only this computer has it.
    Device,
}

/// `marks` tells whether the folder keeps marks of our own on the server.
pub fn pins(provider: &str, marks: bool) -> Kept {
    if provider == "imap" && marks {
        Kept::Server
    } else {
        Kept::Device
    }
}

/// The notice for a command, by the name it is closed under.
pub fn notice(action: &str, provider: &str, marks: bool) -> Option<(&'static str, &'static str)> {
    match action {
        "Pin" => Some(match pins(provider, marks) {
            Kept::Server => (
                "pin-server",
                "Pins are saved in this mailbox. Bareed shows them on your other computers. Other mail apps may not.",
            ),
            Kept::Device => (
                "pin-device",
                "Pins in this account are saved only on this computer.",
            ),
        }),
        // The folder is on the server, the time is not: no server wakes it.
        "Snooze" | "Tomorrow 08:00" | "Monday 08:00" => Some((
            "snooze",
            "Only this computer brings snoozed mail back, and only while Bareed is open. If Bareed is closed at that time, the message comes back when you next open it.",
        )),
        _ => None,
    }
}

/// The notice to show now, unless it was closed before.
pub fn due(
    store: Option<&Store>,
    account: &str,
    provider: &str,
    folder: &str,
    action: &str,
) -> Option<(&'static str, &'static str)> {
    let marks = store.is_some_and(|s| s.keeps_marks(account, folder));
    notice(action, provider, marks)
        .filter(|(name, _)| !store.is_some_and(|s| s.notice_closed(name)))
}
