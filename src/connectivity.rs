use chrono::{DateTime, Months, Utc};
use serde_json::Value;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Default)]
pub struct Policy(AtomicU8);
pub static POLICY: Policy = Policy(AtomicU8::new(0));

#[cfg(test)]
thread_local! {
    static OFFLINE_HERE: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}
/// While `off` is set, this thread works offline. Tests share one process, and one that
/// pauses the connection must not stop the others.
#[cfg(test)]
pub fn offline_on_this_thread(off: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    OFFLINE_HERE.set(Some(off));
}

// One atomic snapshot shared by the scheduler and network workers.
// Low bits pause traffic and optional downloads. Upper bits hold months.
impl Policy {
    pub fn set(&self, value: u8) -> bool {
        let was = self.0.swap(value, Ordering::AcqRel);
        was & 1 != 0 && value & 1 == 0
    }

    pub fn paused(&self) -> bool {
        #[cfg(test)]
        if OFFLINE_HERE
            .with_borrow(|off| off.as_ref().is_some_and(|off| off.load(Ordering::SeqCst)))
        {
            return true;
        }
        self.0.load(Ordering::Acquire) & 1 != 0
    }

    pub fn optional_downloads(&self) -> bool {
        self.0.load(Ordering::Acquire) & 3 == 0
    }

    pub fn months(&self) -> u8 {
        self.0.load(Ordering::Acquire) >> 2
    }
}

pub fn requires_connection(provider: &str, detail: &Value) -> bool {
    matches!(provider, "outlook" | "proton-native")
        && detail["hasAttachments"] == true
        && detail["attachmentsCached"] != true
}

pub fn outside_history(message: &Value, now: DateTime<Utc>, months: u8) -> bool {
    months != 0
        && message["receivedDateTime"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .zip(now.checked_sub_months(Months::new(months.into())))
            .is_some_and(|(date, limit)| date < limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn microsoft_and_proton_keep_selected_files() {
        for provider in ["outlook", "proton-native"] {
            let mut detail = json!({"hasAttachments":true});
            assert!(requires_connection(provider, &detail));
            detail["attachmentsCached"] = json!(true);
            assert!(!requires_connection(provider, &detail));
        }
    }

    #[test]
    fn history_uses_calendar_months_and_keeps_unknown_dates() {
        let now = "2024-03-31T10:00:00Z".parse().unwrap();
        let old = json!({"receivedDateTime":"2024-02-29T09:59:59Z"});
        assert!(outside_history(&old, now, 1));
        for months in [0, 3, 12] {
            assert!(!outside_history(&old, now, months));
        }
        assert!(!outside_history(&json!({}), now, 1));
    }

    #[test]
    fn reconnect_only_once_per_pause() {
        let policy = Policy::default();
        assert!(!policy.set(1));
        assert!(!policy.set(3));
        assert!(policy.set(2));
        assert!(!policy.set(2));
    }
}
