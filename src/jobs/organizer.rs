use super::*;
use crate::{
    calendar::{extras, LOCAL},
    i18n::{tr, tr1},
};
use std::io::Read;

#[cfg(test)]
mod tests;

pub(super) fn periodic(s: &Store, a: &str, now: i64) -> Result<Value> {
    if a == LOCAL {
        if !crate::connectivity::POLICY.paused() {
            let _guard = s.lock_event(LOCAL, "optional-refresh");
            if extras::refresh(s, extras::download).is_err() {
                tracing::warn!(event = "calendar.sources_unavailable");
            }
        }
        return Ok(json!({"forecast":extras::forecast(s)?}));
    }
    if s.run_retention(a, now).is_err() {
        tracing::warn!(event = "retention.failed");
    }
    if s.config(a)?["notesEnabled"] == true && !crate::connectivity::POLICY.paused() {
        if let Ok(conflicts) = sync_notes(s, a) {
            return Ok(json!({"conflicts":conflicts}));
        }
        tracing::warn!(event = "notes.unavailable");
    }
    Ok(json!({}))
}
fn sync_notes(s: &Store, a: &str) -> Result<usize> {
    require_connection()?;
    let config = s.config(a)?;
    s.sync_notes_with(a, |request| {
        call(s, &config, json!({"op":"onenote","note":request}))
    })
    .map_err(|_| tr("OneNote is unavailable. Your notes are saved locally.").into())
}
pub(super) fn action(s: &Store, a: &str, b: &Value, now: i64) -> Result<Value> {
    match val(b, "/action").as_str() {
        "sources" => {
            // Feed URLs can contain private sharing keys. Only expose the host label.
            let sources = s.extras(LOCAL, "sources")?.into_iter().map(|source|
                json!({"id":source["id"],"label":source["label"],"country":source["country"],"coords":source["coords"]})
            ).collect::<Vec<_>>();
            return Ok(json!({"panel":"sources","sources":sources}));
        }
        "import" => {
            let target = val(b, "/target");
            if target != crate::store::local::CALENDAR {
                require_connection()?;
            }
            let Some(path) = rfd::FileDialog::new()
                .add_filter(tr("Calendar files"), &["ics"])
                .pick_file()
            else {
                return Ok(json!({}));
            };
            let mut data = vec![];
            std::fs::File::open(path)?
                .take(crate::invitation::MAX_FILE as u64 + 1)
                .read_to_end(&mut data)?;
            let count = extras::import(s, a, &target, &data)?;
            return Ok(json!({"note":tr1("Events imported: {}",&count)}));
        }
        "export-ics" => {
            let mut events = Vec::new();
            for page in 0.. {
                let items = s.items(a, "calendar", "", page, &|| false)?;
                let more = items.len() > crate::store::PAGE;
                for entry in items.into_iter().take(crate::store::PAGE) {
                    if let Ok(rec) = s.record(a, "calendar", &entry.id) {
                        events.push(rec);
                    }
                }
                if !more || events.len() >= 5_000 {
                    break;
                }
            }
            let ics =
                crate::invitation::calendar_export(&events).ok_or(tr("No events to export."))?;
            let path = if let Some(p) = b["path"].as_str().filter(|p| !p.is_empty()) {
                std::path::PathBuf::from(p)
            } else {
                let Some(p) = rfd::FileDialog::new()
                    .set_file_name("calendar.ics")
                    .add_filter(tr("Calendar files"), &["ics"])
                    .save_file()
                else {
                    return Ok(json!({}));
                };
                p
            };
            crate::message_view::atomic_save(
                &path,
                &crate::message_view::Cancellation::default(),
                |file| {
                    use std::io::Write as _;
                    file.write_all(ics.as_bytes())?;
                    Ok(())
                },
            )
            .map_err(|_| tr("Could not export the calendar file."))?;
            return Ok(json!({"note": tr("Calendar exported.")}));
        }
        "subscribe" => {
            extras::subscribe(s, &val(b, "/url"))?;
        }
        "disable" => extras::disable(s, &val(b, "/id"))?,
        "holidays" => extras::holidays(s, &val(b, "/country"))?,
        "weather" => extras::weather(s, &val(b, "/location"))?,
        "notes" | "sync-notes" => {
            let n = if b["action"] == "sync-notes" {
                sync_notes(s, a)?
            } else {
                0
            };
            let enabled = a != LOCAL && s.config(a)?["notesEnabled"] == true;
            return Ok(
                json!({"panel":"notes","items":s.notes(a)?,"enabled":enabled,"conflicts":n}),
            );
        }
        "save-note" => {
            let note = s.edit_note(a, &b["base"], &val(b, "/text"))?;
            let message = if note["conflict"] == true {
                tr("Both versions of the note were saved.")
            } else {
                tr("Note saved on this computer.")
            };
            return Ok(
                json!({"note":message,"syncNotes":a!=LOCAL&&s.config(a)?["notesEnabled"]==true}),
            );
        }
        "storage" => return s.storage_report(a),
        "preview-policy" => return s.retention_plan(a, &b["policy"], now),
        "save-policy" => {
            let _guard = s.lock_event(a, "retention");
            s.retention_plan(a, &b["policy"], now)?;
            s.put_extra(a, "policy", "daily", &b["policy"])?;
            tracing::info!(
                event = "retention.saved",
                exit = b["policy"]["exit"] == true
            );
            return Ok(json!({"note":tr("Retention settings saved.")}));
        }
        "transfer" => {
            let mut request = b.clone();
            if !b["path"].is_string() {
                let dialog = rfd::FileDialog::new();
                let path = match val(b, "/format").as_str() {
                    "import" => dialog
                        .add_filter(tr("Mail archives"), &["pst", "mbox"])
                        .pick_file(),
                    "directory" => {
                        request["format"] = json!("import");
                        dialog.pick_folder()
                    }
                    "mbox" => dialog.set_file_name("archive.mbox").save_file(),
                    _ => dialog.set_file_name("archive.pst").save_file(),
                };
                let Some(path) = path else {
                    return Ok(json!({}));
                };
                request["path"] = json!(path.to_str().ok_or(tr("Invalid file name."))?);
            }
            return crate::archive::transfer(s, a, &request).map_err(|e| {
                tracing::warn!(event = "archive.failed");
                if e.is::<std::io::Error>() {
                    tr("Could not open or save the archive. Choose a new file.").into()
                } else {
                    e
                }
            });
        }
        _ => return Err(tr("Unsupported action.").into()),
    }
    Ok(
        json!({"forecast":extras::forecast(s)?,"refreshSources":b["action"]=="subscribe"||b["action"]=="weather","note":tr("Calendar sources saved.")}),
    )
}
