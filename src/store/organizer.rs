//! Encrypted per-mailbox state. Lock only across local changes, never across HTTP.
use super::*;
use crate::calendar::LOCAL;
fn setting(a: &str, kind: &str, id: &str) -> Vec<u8> {
    key(&["organizer-extra", a, kind, id])
}
impl Store {
    pub(crate) fn extra(&self, a: &str, kind: &str, id: &str) -> Result<Value> {
        Ok(self
            .db
            .get(setting(a, kind, id))?
            .map(|v| self.unpack(&v))
            .transpose()?
            .unwrap_or_default())
    }
    pub(crate) fn extras(&self, a: &str, kind: &str) -> Result<Vec<Value>> {
        self.rows(key(&["organizer-extra", a, kind]))
            .map(|r| self.unpack(&r?.1))
            .collect()
    }
    pub(crate) fn put_extra(&self, a: &str, kind: &str, id: &str, v: &Value) -> Result<()> {
        let tx = self.synced_tx();
        tx.put(setting(a, kind, id), self.pack(v))?;
        self.commit(tx)
    }
    /// A disabled or replaced source can never publish a late response. Feed
    /// IDs are namespaced and only the previous snapshot's own records can go.
    pub(crate) fn replace_feed(
        &self,
        before: &Value,
        next: &Value,
        events: &[Value],
    ) -> Result<()> {
        let id = val(before, "/id");
        let k = setting(LOCAL, "sources", &id);
        self.retrying(|| {
            let tx = self.tx();
            let Some(data) = tx.get_for_update(&k, true)? else {
                return Ok(());
            };
            let previous = self.unpack(&data)?;
            if previous != *before {
                return Ok(());
            }
            for old in previous["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let key = Self::record_key(LOCAL, "calendar", old);
                if let Some(data) = tx.get_for_update(&key, true)? {
                    if self.unpack(&data)?["feed"] == id {
                        tx.delete(key)?;
                    }
                }
            }
            if next.is_null() {
                tx.delete(&k)?;
            } else {
                let mut saved = next.clone();
                let mut ids = vec![];
                for event in events {
                    let mut record = event.clone();
                    let eid = format!("feed-{id}-{}", val(event, "/id"));
                    record["id"] = json!(eid);
                    record["feed"] = json!(id);
                    if let Some(master) = event["seriesMasterId"].as_str() {
                        record["seriesMasterId"] = json!(format!("feed-{id}-{master}"));
                    }
                    tx.put(
                        Self::record_key(LOCAL, "calendar", &eid),
                        self.pack(&record),
                    )?;
                    ids.push(eid);
                }
                saved["items"] = json!(ids);
                tx.put(&k, self.pack(&saved))?;
            }
            Self::mark_organizer_edit(&tx, LOCAL, "calendar")?;
            self.commit(tx)?;
            self.calendar_changed();
            Ok(())
        })
    }
    pub(crate) fn notes(&self, a: &str) -> Result<Vec<Value>> {
        self.extras(a, "notes")
    }
    /// A stale editor gets a new ID. Even a reconnect that finishes while
    /// the editor is open must leave the user's version intact.
    pub(crate) fn edit_note(&self, a: &str, base: &Value, text: &str) -> Result<Value> {
        if text.trim().is_empty() {
            return Err(crate::i18n::tr("Enter note text.").into());
        }
        let id = val(base, "/id");
        self.retrying(|| {
            let tx = self.synced_tx();
            let existing = tx
                .get_for_update(setting(a, "notes", &id), true)?
                .map(|v| self.unpack(&v))
                .transpose()?;
            let current = existing.as_ref() == Some(base);
            let mut note = if current {
                base.clone()
            } else {
                json!({"id":uid(),"conflict":!id.is_empty()})
            };
            note["text"] = json!(text);
            note["dirty"] = json!(true);
            note["version"] = json!(uid());
            tx.put(setting(a, "notes", &val(&note, "/id")), self.pack(&note))?;
            self.commit(tx)?;
            tracing::info!(event = "notes.saved", forked = !current && !id.is_empty());
            Ok(note)
        })
    }
    pub(crate) fn sync_notes_with(
        &self,
        a: &str,
        mut call: impl FnMut(Value) -> Result<Value>,
    ) -> Result<usize> {
        let mut conflicts = 0;
        let mut unavailable = false;
        for note in self.notes(a)? {
            let id = val(&note, "/id");
            let _lock = self.lock_event(a, &format!("notes-{id}"));
            if self.extra(a, "notes", &id)? != note {
                continue;
            }
            let mut next = note.clone();
            let mut fork = None;
            if note["page"].is_string() {
                let Ok(remote) =
                    call(json!({"action":"read","id":note["page"],"revision":note["revision"]}))
                else {
                    // A removed or inaccessible page must not block other queued notes.
                    unavailable = true;
                    continue;
                };
                if !remote["revision"].is_string() {
                    unavailable = true;
                    continue;
                }
                if remote["revision"] != note["revision"] {
                    let Some(text) = remote["text"].as_str().filter(|s| !s.trim().is_empty())
                    else {
                        unavailable = true;
                        continue;
                    };
                    if note["dirty"] == true && text != val(&note, "/text") {
                        fork = Some(
                            json!({"id":uid(),"version":uid(),"conflict":true,"dirty":true,"text":note["text"]}),
                        );
                    }
                    next["text"] = json!(text);
                    next["revision"] = remote["revision"].clone();
                    next["dirty"] = json!(false);
                }
            }
            if next["dirty"] == true {
                // OneNote content PATCH has no atomic revision precondition. Write
                // a new page so a simultaneous edit never destroys the prior page.
                let created = call(json!({"action":"create","text":next["text"]}))?;
                if !created["id"].is_string() || !created["revision"].is_string() {
                    return Err("missing note revision".into());
                }
                next["page"] = created["id"].clone();
                next["revision"] = created["revision"].clone();
                next["dirty"] = json!(false);
            }
            if next == note {
                continue;
            }
            next["version"] = json!(uid());
            let k = setting(a, "notes", &id);
            let conflict = self.retrying(|| {
                let tx = self.synced_tx();
                let Some(bytes) = tx.get_for_update(&k, true)? else {
                    return Ok(false);
                };
                let raced = self.unpack(&bytes)? != note;
                if raced {
                    // Local edit during the round trip. Keep the network result as a second note.
                    let mut other = next.clone();
                    other["id"] = json!(uid());
                    other["conflict"] = json!(true);
                    tx.put(setting(a, "notes", &val(&other, "/id")), self.pack(&other))?;
                } else {
                    if let Some(copy) = &fork {
                        tx.put(setting(a, "notes", &val(copy, "/id")), self.pack(copy))?;
                    }
                    tx.put(&k, self.pack(&next))?;
                }
                self.commit(tx)?;
                Ok(raced || fork.is_some())
            })?;
            conflicts += usize::from(conflict);
        }
        tracing::info!(event = "notes.synced", conflicts, unavailable);
        if unavailable {
            return Err(
                crate::i18n::tr("OneNote is unavailable. Your notes are saved locally.").into(),
            );
        }
        Ok(conflicts)
    }
}
