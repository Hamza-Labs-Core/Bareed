use crate::{focused, i18n, store::val, Desktop};
use chrono::{Local, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{LazyLock, RwLock},
};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    mailboxes: HashMap<String, Mailbox>,
    quiet: Option<(u32, u32)>,
    until: i64,
    reminder: u8,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Mailbox {
    muted: bool,
    focused: bool,
    favorites_only: bool,
    favorites: String,
    folders: HashMap<String, bool>,
    sound: u8,
}
pub static PREFS: LazyLock<RwLock<Preferences>> = LazyLock::new(Default::default);

impl Preferences {
    pub fn enabled(&self, account: &str, folder: &str, inbox: bool) -> bool {
        self.mailboxes.get(account).map_or(inbox, |m| {
            !m.muted && m.folders.get(folder).copied().unwrap_or(inbox)
        })
    }
    pub fn accepts(&self, account: &str, msg: &Value) -> bool {
        self.mailboxes.get(account).is_none_or(|m| {
            let sender = focused::sender_address(msg);
            (!m.focused || focused::classification_of(msg) == focused::FOCUSED)
                && (!m.favorites_only
                    || (!sender.is_empty()
                        && m.favorites
                            .split([',', ';', '،'])
                            .any(|a| crate::rules::fold_address_raw(a.trim()) == sender)))
        })
    }
    fn paused(&self, now: i64, hour: u32) -> bool {
        now < self.until
            || self.quiet.is_some_and(|(start, end)| {
                if start > end {
                    hour >= start || hour < end
                } else {
                    (start..end).contains(&hour)
                }
            })
    }
    pub fn quiet_now(&self) -> bool {
        let now = Local::now();
        self.paused(now.timestamp(), now.hour())
    }
    pub fn mail_sound(&self, account: &str) -> u8 {
        self.mailboxes.get(account).map_or(0, |m| m.sound)
    }
    pub fn reminder_sound(&self) -> u8 {
        self.reminder
    }
}

#[derive(Clone)]
pub struct Target {
    pub account: String,
    pub id: String,
    pub folder: String,
}
impl Target {
    fn index<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Option<usize> {
        ids.into_iter().position(|id| id == self.account)
    }
    fn job(&self, action: &str) -> Option<(&str, Value)> {
        let kind = match action {
            "read" => "mark read",
            "flag" => "flag",
            _ => return None,
        };
        Some((
            &self.account,
            json!({"op":"mail","id":self.id,"body":{"type":kind}}),
        ))
    }
    pub fn activate(&self, action: &str, ui: &Desktop) {
        crate::with_state(|w| {
            let Some(index) = self.index(w.accounts.iter().map(|a| a.id.as_str())) else {
                ui.set_status(i18n::tr("Account not found").into());
                return;
            };
            if matches!(action, "open" | "reply" | "") {
                if !ui.get_form().is_empty() || ui.get_cat_manage_open() {
                    ui.set_status(i18n::tr("Close the dialog before opening mail.").into());
                    return;
                }
                if let Err(e) = w.open_alert(index, self, action == "reply", ui) {
                    ui.set_status(e.to_string().into())
                }
                return;
            }
            let job = if action == "delete" {
                let Some(trash) = w.accounts[index].folders.iter().find(|f| f.2 == "trash") else {
                    ui.set_status(
                        i18n::tr("This mailbox has no matching destination folder").into(),
                    );
                    return;
                };
                json!({"op":"mail","id":self.id,"body":{"type":"move","value":trash.0}})
            } else if let Some((_, job)) = self.job(action) {
                job
            } else {
                return;
            };
            let queued = crate::background(&self.account, job);
            tracing::debug!(queued, "Alert action submitted");
            ui.set_status(
                if queued {
                    i18n::tr("Mail action queued.")
                } else {
                    i18n::tr("Background workers are busy. Try again shortly.")
                }
                .into(),
            );
        })
    }
}

pub fn actions() -> [(&'static str, &'static str); 4] {
    [
        ("reply", i18n::tr("Reply")),
        ("delete", i18n::tr("Delete")),
        ("flag", i18n::tr("Flag")),
        ("read", i18n::tr("Mark read")),
    ]
}

pub fn target(account: &str, m: &Value) -> Target {
    Target {
        account: account.into(),
        id: val(m, "/id"),
        folder: val(m, "/folder"),
    }
}
fn sound_name(sound: u8) -> &'static str {
    match sound {
        0 => i18n::tr("Mail chime"),
        1 => i18n::tr("Information"),
        2 => i18n::tr("Warning"),
        _ => i18n::tr("Silent"),
    }
}

pub fn show(ui: &Desktop, account: &crate::store::Account) {
    let p = PREFS.read().unwrap_or_else(|e| e.into_inner());
    let default = Mailbox::default();
    let m = p.mailboxes.get(&account.id).unwrap_or(&default);
    let folder = account
        .folders
        .iter()
        .find(|f| f.0 == ui.get_alert_folder_id().as_str() && !f.3)
        .or_else(|| account.folders.iter().find(|f| f.2 == "inbox"))
        .or_else(|| account.folders.iter().find(|f| !f.3));
    ui.set_alert_folder_id(folder.map_or("", |f| f.0.as_str()).into());
    ui.set_alert_folder(
        folder
            .map_or(i18n::tr("No folders"), |f| f.1.as_str())
            .into(),
    );
    ui.set_alert_folder_on(
        folder.is_some_and(|f| m.folders.get(&f.0).copied().unwrap_or(f.2 == "inbox")),
    );
    ui.set_alert_enabled(!m.muted);
    ui.set_alert_focused(m.focused);
    ui.set_alert_favorites(m.favorites_only);
    ui.set_alert_addresses(m.favorites.as_str().into());
    ui.set_alert_sound(sound_name(m.sound).into());
    ui.set_reminder_sound(sound_name(p.reminder).into());
    ui.set_alert_quiet(p.quiet.is_some());
    let (start, end) = p.quiet.unwrap_or((22, 7));
    ui.set_alert_start(start.to_string().into());
    ui.set_alert_end(end.to_string().into());
    let status = if p.until > Local::now().timestamp() {
        i18n::tr1(
            "Paused until {}",
            &chrono::DateTime::from_timestamp(p.until, 0)
                .unwrap_or_default()
                .with_timezone(&Local)
                .format("%H:%M"),
        )
    } else if p.quiet_now() {
        i18n::tr("Quiet hours").into()
    } else {
        i18n::tr("Alerts active").into()
    };
    ui.set_alert_status(status.into());
}

pub fn change(ui: &Desktop, account: &crate::store::Account, key: &str) -> Option<String> {
    if key == "folder" {
        let mut folders = account.folders.iter().filter(|f| !f.3);
        let first = folders.clone().next();
        let _ = folders.position(|f| f.0 == ui.get_alert_folder_id().as_str());
        if let Some(next) = folders.next().or(first) {
            ui.set_alert_folder_id(next.0.as_str().into())
        }
        show(ui, account);
        return None;
    }
    let mut p = PREFS.write().unwrap_or_else(|e| e.into_inner());
    let m = p.mailboxes.entry(account.id.clone()).or_default();
    match key {
        "enabled" => m.muted = !m.muted,
        "focused" => m.focused = !m.focused,
        "favorites" => m.favorites_only = !m.favorites_only,
        "addresses" => m.favorites = ui.get_alert_addresses().to_string(),
        "toggle" => {
            m.folders.insert(
                ui.get_alert_folder_id().to_string(),
                !ui.get_alert_folder_on(),
            );
        }
        "mail" => m.sound = (m.sound + 1) % 4,
        "reminder" => p.reminder = (p.reminder + 1) % 4,
        "preview-mail" | "preview-reminder" => {
            let sound = if key == "preview-mail" {
                m.sound
            } else {
                p.reminder
            };
            drop(p);
            #[cfg(windows)]
            crate::tray::play(sound);
            #[cfg(unix)]
            crate::unix::play(sound);
            return None;
        }
        "quiet" => {
            let hour = |s: slint::SharedString| {
                s.trim()
                    .chars()
                    .map(|c| match c {
                        '٠'..='٩' => char::from(b'0' + (c as u32 - '٠' as u32) as u8),
                        _ => c,
                    })
                    .collect::<String>()
                    .parse::<u32>()
                    .ok()
                    .filter(|h| *h < 24)
            };
            let range = hour(ui.get_alert_start())
                .zip(hour(ui.get_alert_end()))
                .filter(|(a, b)| a != b);
            if range.is_none() {
                ui.set_status(i18n::tr("Enter two different hours from 0 to 23.").into());
                return None;
            }
            p.quiet = range;
        }
        "off" => p.quiet = None,
        "15" | "60" | "240" => {
            p.until = Local::now().timestamp()
                + match key {
                    "15" => 900,
                    "60" => 3600,
                    _ => 14400,
                }
        }
        "resume" => p.until = 0,
        _ => return None,
    }
    let raw = serde_json::to_string(&*p).ok();
    drop(p);
    show(ui, account);
    ui.set_status(i18n::tr1("Alert settings updated. {}", &ui.get_alert_status()).into());
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muted_inbox_and_active_folder_are_independent_per_mailbox() {
        let mut prefs = Preferences::default();
        let a = prefs.mailboxes.entry("a".into()).or_default();
        a.folders.insert("in".into(), false);
        a.folders.insert("work".into(), true);
        assert!(!prefs.enabled("a", "in", true));
        assert!(prefs.enabled("a", "work", false));
        assert!(prefs.enabled("b", "in", true));
        assert!(!prefs.enabled("b", "work", false));
    }

    #[test]
    fn focused_and_favorite_filters_both_apply() {
        let mut prefs = Preferences::default();
        let m = prefs.mailboxes.entry("a".into()).or_default();
        m.focused = true;
        m.favorites_only = true;
        m.favorites = "other@test.invalid، Friend@test.invalid".into();
        let mut msg = json!({"from":{"emailAddress":{"address":"friend@test.invalid"}}});
        assert!(prefs.accepts("a", &msg));
        msg["inferenceClassification"] = json!("other");
        assert!(!prefs.accepts("a", &msg));
        msg["inferenceClassification"] = json!("focused");
        msg["from"]["emailAddress"]["address"] = json!("stranger@test.invalid");
        assert!(!prefs.accepts("a", &msg));
    }

    #[test]
    fn quiet_hours_and_pause_expire_at_the_boundary() {
        let p = Preferences {
            quiet: Some((22, 7)),
            until: 100,
            ..Default::default()
        };
        assert!(p.paused(99, 12));
        assert!(p.paused(100, 22));
        assert!(p.paused(101, 6));
        assert!(!p.paused(101, 7));
    }

    #[test]
    fn old_alert_keeps_original_mailbox_and_message_after_switch() {
        let t = Target {
            account: "old".into(),
            id: "one".into(),
            folder: "in".into(),
        };
        let accounts = ["new", "old"];
        assert_eq!(t.index(accounts), Some(1));
        assert_eq!(t.index(["new"]), None);
        let (account, job) = t.job("read").unwrap();
        assert_eq!(account, "old");
        assert_eq!(
            job,
            serde_json::json!({"op":"mail","id":"one","body":{"type":"mark read"}})
        );
        assert!(t.job("unknown").is_none());
    }
}
