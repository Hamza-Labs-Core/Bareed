//! Writes a whole calendar as one iCalendar file, an event at a time, so its
//! size never depends on memory. Everything the file leaves out is counted.
use super::render_event;
use crate::{bidi::strip_bidi_controls, store::val, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io::Write};

/// How many identifiers an export keeps in memory, about a megabyte.
const MAX_MEMORY_UIDS: usize = 16_384;

/// The identifiers already in the file, as digests with a key of this export.
/// Past `limit` they move to a private temporary folder, so neither memory
/// use nor the odds of a clash grow with the calendar.
struct UidSet {
    salt: [u8; 32],
    limit: usize,
    memory: HashSet<[u8; 32]>,
    disk: Option<Spill>,
}
/// The database closes before its folder goes: fields drop in this order.
struct Spill {
    db: rocksdb::DB,
    _folder: tempfile::TempDir,
}
impl Spill {
    fn new() -> Result<Self> {
        let folder = tempfile::tempdir()?;
        crate::security::directory(folder.path())?;
        let mut opts = rocksdb::Options::default();
        opts.create_if_missing(true);
        opts.set_write_buffer_size(1 << 20);
        opts.set_max_open_files(32);
        let db = rocksdb::DB::open(&opts, folder.path())?;
        Ok(Self {
            db,
            _folder: folder,
        })
    }
    fn put(&self, key: &[u8; 32]) -> Result<()> {
        // Nothing reads the folder after a crash, so it needs no log.
        let mut opts = rocksdb::WriteOptions::default();
        opts.disable_wal(true);
        Ok(self.db.put_opt(key, b"", &opts)?)
    }
}
impl UidSet {
    fn with_limit(limit: usize) -> Result<Self> {
        let mut salt = [0; 32];
        getrandom::fill(&mut salt).map_err(|_| "Secure randomness unavailable.")?;
        Ok(Self {
            salt,
            limit,
            memory: HashSet::new(),
            disk: None,
        })
    }
    fn key(&self, uid: &str) -> [u8; 32] {
        let digest = Sha256::new().chain_update(self.salt).chain_update(uid);
        digest.finalize().into()
    }
    fn contains(&self, uid: &str) -> Result<bool> {
        let key = self.key(uid);
        Ok(match &self.disk {
            Some(disk) => disk.db.get_pinned(key)?.is_some(),
            None => self.memory.contains(&key),
        })
    }
    /// False when the identifier was already there.
    fn insert(&mut self, uid: &str) -> Result<bool> {
        if self.contains(uid)? {
            return Ok(false);
        }
        let key = self.key(uid);
        if self.disk.is_none() && self.memory.len() >= self.limit {
            let disk = Spill::new()?;
            for key in std::mem::take(&mut self.memory) {
                disk.put(&key)?;
            }
            self.disk = Some(disk);
        }
        match &self.disk {
            Some(disk) => disk.put(&key)?,
            None => {
                self.memory.insert(key);
            }
        }
        Ok(true)
    }
}

/// What an export wrote and what it had to leave out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Exported {
    pub events: usize,
    /// Stored events that could not be read.
    pub unreadable: usize,
    /// Events without a usable start or end.
    pub unrendered: usize,
    /// Repeating events written as the one event that starts them.
    pub single: usize,
    pub bytes: usize,
}
impl Exported {
    pub fn left_out(&self) -> usize {
        self.unreadable + self.unrendered
    }
}

/// The event as its `VEVENT` lines, without untrusted direction controls, or
/// `None` if it has no usable time. `seen` keeps every identifier in the file
/// unique: calendar programs merge or refuse events that share one. An event
/// that is left out does not use up its identifier.
fn component(event: &Value, seen: &mut UidSet, now: DateTime<Utc>) -> Result<Option<String>> {
    let mut uid = strip_bidi_controls(&val(event, "/iCalUId"));
    uid.retain(|c| !c.is_control());
    uid = uid.trim().to_owned();
    if uid.is_empty() || seen.contains(&uid)? {
        let base = format!("{:x}", Sha256::digest(val(event, "/id").as_bytes()));
        uid = format!("{base}@bareed.localhost");
        let mut n = 1usize;
        while seen.contains(&uid)? {
            uid = format!("{base}-{n}@bareed.localhost");
            n += 1;
        }
    }
    let mut named = event.clone();
    named["iCalUId"] = json!(uid);
    let file = render_event(&named, None, &[], event["isCancelled"] == true, now);
    let text = file.as_deref().and_then(|file| {
        let start = file.find("BEGIN:VEVENT\r\n")?;
        let end = file.rfind("END:VCALENDAR")?;
        // The finished text, as an HTML agenda can hide controls in entities.
        file.get(start..end).map(strip_bidi_controls)
    });
    if text.is_some() {
        seen.insert(&uid)?;
    }
    Ok(text)
}

/// Writes `events` to `out`. An event that could not be read comes as `None`
/// and is counted; an error stops the export, as the rest is then unknown.
pub(crate) fn calendar_export(
    events: impl Iterator<Item = Result<Option<Value>>>,
    out: &mut impl Write,
) -> Result<Exported> {
    write_events(events, out, UidSet::with_limit(MAX_MEMORY_UIDS)?)
}
fn write_events(
    events: impl Iterator<Item = Result<Option<Value>>>,
    out: &mut impl Write,
    mut seen: UidSet,
) -> Result<Exported> {
    let now = Utc::now();
    let mut done = Exported::default();
    let mut put = |text: &str| -> Result<usize> {
        out.write_all(text.as_bytes())?;
        Ok(text.len())
    };
    done.bytes += put("BEGIN:VCALENDAR\r\nPRODID:-//Hamza Labs//Bareed//EN\r\nVERSION:2.0\r\nCALSCALE:GREGORIAN\r\n")?;
    for event in events {
        let Some(event) = event? else {
            done.unreadable += 1;
            continue;
        };
        let Some(text) = component(&event, &mut seen, now)? else {
            done.unrendered += 1;
            continue;
        };
        done.bytes += put(&text)?;
        done.events += 1;
        done.single += usize::from(event["recurrence"].is_object() || event["repeats"] == true);
    }
    done.bytes += put("END:VCALENDAR\r\n")?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invitation::calendar_items;

    #[test]
    fn a_calendar_of_several_events_reads_back() {
        let events = vec![
            json!({
                "iCalUId": "exp-1@example.test",
                "sequence": 0,
                "subject": "Sprint\u{202E} Planning",
                "isAllDay": false,
                "start": {"dateTime": "2026-12-20T09:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-20T10:00:00", "timeZone": "UTC"},
                "location": {"displayName": "Room A"}
            }),
            json!({
                "iCalUId": "exp-2@example.test",
                "sequence": 0,
                "subject": "مراجعة المشروع",
                "isAllDay": false,
                "start": {"dateTime": "2026-12-21T13:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-21T14:00:00", "timeZone": "UTC"}
            }),
        ];
        let mut file: Vec<u8> = vec![];
        let done = calendar_export(events.into_iter().map(|e| Ok(Some(e))), &mut file).unwrap();
        assert_eq!((done.events, done.left_out(), done.single), (2, 0, 0));
        assert_eq!(done.bytes, file.len());
        let text = std::str::from_utf8(&file).unwrap();
        assert!(!text.chars().any(crate::bidi::is_bidi_control));
        assert!(text.split("\r\n").all(|line| line.len() <= 75));
        let parsed = calendar_items(&file).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].subject, "Sprint Planning");
        assert_eq!(parsed[1].subject, "مراجعة المشروع");
    }

    fn event(id: &str, uid: Option<&str>) -> Value {
        let mut v = json!({
            "id": id,
            "subject": "Review",
            "start": {"dateTime": "2026-12-20T09:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-20T10:00:00", "timeZone": "UTC"}
        });
        if let Some(uid) = uid {
            v["iCalUId"] = json!(uid);
        }
        v
    }
    /// The identifiers in the file of `events`, and its text.
    fn exported(events: Vec<Value>, limit: usize) -> (Vec<String>, String) {
        let mut file: Vec<u8> = vec![];
        let events = events.into_iter().map(|e| Ok(Some(e)));
        write_events(events, &mut file, UidSet::with_limit(limit).unwrap()).unwrap();
        let text = String::from_utf8(file).unwrap();
        let uids = text
            .replace("\r\n ", "")
            .lines()
            .filter_map(|l| l.strip_prefix("UID:").map(str::to_owned))
            .collect();
        (uids, text)
    }
    fn assert_distinct(uids: &[String], count: usize) {
        assert_eq!(uids.len(), count);
        assert_eq!(uids.iter().collect::<HashSet<_>>().len(), count, "{uids:?}");
    }

    #[test]
    fn events_without_identifiers_of_their_own_never_share_one() {
        let taken = format!("{:x}@bareed.localhost", Sha256::digest(b"same"));
        let (uids, _) = exported(
            vec![
                event("other", Some(&taken)),
                event("same", None),
                event("same", None),
                event("", None),
                event("", Some(" \u{202E}\r\n")),
                event("late", Some(&taken)),
            ],
            16,
        );
        assert_distinct(&uids, 6);
        assert_eq!(uids[0], taken);
    }

    #[test]
    fn an_event_left_out_does_not_use_up_its_identifier() {
        let mut undated = event("a", Some("keep@example.test"));
        undated["start"] = Value::Null;
        let (uids, _) = exported(vec![undated, event("b", Some("keep@example.test"))], 16);
        assert_eq!(uids, ["keep@example.test"]);
    }

    #[test]
    fn identifiers_past_the_memory_limit_are_still_unique() {
        // Every fourth event repeats an identifier of before or after the spill.
        let events = (0..20)
            .map(|i| {
                let uid = if i % 4 == 3 { i - 3 } else { i };
                event(&format!("e{i}"), Some(&format!("u{uid}@example.test")))
            })
            .collect();
        let (uids, _) = exported(events, 4);
        assert_distinct(&uids, 20);
        let own = uids.iter().filter(|u| u.ends_with("@example.test"));
        assert_eq!(own.count(), 15);

        let mut seen = UidSet::with_limit(4).unwrap();
        for i in 0..20 {
            let uid = i.to_string();
            assert!(!seen.contains(&uid).unwrap() && seen.insert(&uid).unwrap());
        }
        for i in 0..20 {
            let uid = i.to_string();
            assert!(seen.contains(&uid).unwrap() && !seen.insert(&uid).unwrap());
        }
        assert!(seen.memory.is_empty());
        let folder = seen.disk.as_ref().unwrap()._folder.path().to_owned();
        assert!(folder.is_dir());
        drop(seen);
        assert!(!folder.exists());
    }

    #[test]
    fn no_text_of_an_event_carries_direction_controls_into_the_file() {
        let mut v = event("a", Some("u\u{202E}1@example.test"));
        v["body"] = json!({"contentType": "text", "content": "Agenda \u{202E}txt"});
        let mut html = event("b", Some("u1@example.test"));
        html["body"] = json!({"contentType": "html", "content": "<p>Agenda &#x202E;txt</p>"});
        let (uids, text) = exported(vec![v, html], 16);
        assert!(!text.chars().any(crate::bidi::is_bidi_control));
        assert_eq!(text.matches("DESCRIPTION:Agenda txt").count(), 2);
        assert_eq!(uids[0], "u1@example.test");
        assert_distinct(&uids, 2);
    }

    #[test]
    fn a_storage_error_stops_the_export() {
        let events = [Ok(None), Err("storage".into())];
        assert!(calendar_export(events.into_iter(), &mut Vec::<u8>::new()).is_err());
    }
}
