use super::*;
use crate::provider::{graph::drive, protection};
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) struct Review {
    file: Option<attachments::Oversize>,
    readers: BTreeSet<String>,
    pub prompt: String,
    pub uploading: bool,
    pub sharing: bool,
    cancel: Arc<AtomicBool>,
}
impl Drop for Review {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn readers(s: &DraftSession) -> Option<BTreeSet<String>> {
    if s.has_invalid_recipients() || !s.combined_recipient(2).trim().is_empty() {
        return None;
    }
    protection::recipients(&json!({"to":s.combined_recipient(0),"cc":s.combined_recipient(1)})).ok()
}

pub(super) fn attach(id: u64, paths: Vec<PathBuf>, used: u64, count: usize) {
    let mut regular = vec![];
    let mut oversized = vec![];
    for path in paths {
        match attachments::Oversize::open(&path) {
            Some(file) => oversized.push(file),
            None => regular.push(path),
        }
    }
    let (files, mut problems) = attachments::read_picked(&regular, used, count);
    let _ = slint::invoke_from_event_loop(move || {
        if !oversized.is_empty() {
            with_session(id, |s| {
                if s.provider != "outlook" || s.is_signature() {
                    problems.push(i18n::tr("Files over 25 MB need OneDrive on a Microsoft account. Google Drive access is unavailable.").into());
                } else if oversized.len() != 1 || s.is_locked() || s.attaching > 1 {
                    problems.push(i18n::tr("Attach one oversized file at a time.").into());
                } else if let Some(readers) = readers(s) {
                    let file = oversized.remove(0);
                    let names = readers
                        .iter()
                        .map(|a| crate::bidi::safe_address(a))
                        .collect::<Vec<_>>()
                        .join("\n");
                    let prompt = i18n::tr_fmt(
                        "Upload {} ({}) to OneDrive? Microsoft will ask for file access. These people will get read access immediately, even if you never send the message.\n{}",
                        &[
                            &crate::bidi::safe_identity(&file.name),
                            &crate::bidi::isolate_ltr(&attachments::size_label(file.size)),
                            &names,
                        ],
                    );
                    tracing::info!(count = readers.len(), "Reviewing OneDrive recipients");
                    s.file_link = Some(Review {
                        file: Some(file),
                        readers,
                        prompt,
                        uploading: false,
                        sharing: false,
                        cancel: Arc::default(),
                    });
                } else {
                    problems.push(i18n::tr("Enter valid To or Cc addresses first. OneDrive sharing cannot hide Bcc recipients.").into());
                }
            });
        }
        finish_files_attach(id, files, problems);
    });
}

pub(super) fn cancel(id: u64) {
    with_session(id, |s| {
        if s.file_link.as_ref().is_some_and(|r| !r.sharing) {
            s.file_link = None;
            s.status = i18n::tr("Canceled. No access was granted.").into();
            tracing::info!("Canceled before OneDrive access grant");
        }
    });
    refresh_session(id);
}

// The event loop serializes Cancel and permission to start sharing. Until
// it acknowledges this transition the worker may only write a private file.
fn begin_sharing(id: u64, cancel: Arc<AtomicBool>) -> bool {
    let (send, receive) = std::sync::mpsc::channel();
    if slint::invoke_from_event_loop(move || {
        let approved = with_session(id, |s| {
            let current = readers(s);
            let Some(r) = &mut s.file_link else {
                return false;
            };
            if !Arc::ptr_eq(&r.cancel, &cancel)
                || current.as_ref() != Some(&r.readers)
                || is_account_removing(&s.account)
            {
                return false;
            }
            r.sharing = true;
            r.prompt = i18n::tr("Checking OneDrive access for the reviewed recipients…").into();
            true
        })
        .unwrap_or(false);
        refresh_session(id);
        let _ = send.send(approved);
    })
    .is_err()
    {
        return false;
    }
    receive
        .recv_timeout(Duration::from_secs(30))
        .unwrap_or(false)
}

fn insert_link(s: &mut DraftSession, link: &str) -> bool {
    // Inserting a file must not replace a selection or relabel an existing link.
    let selection = s.doc.selection;
    s.doc
        .set_selection(crate::rich_editor::DocSelection::collapsed(selection.focus));
    let inserted = if s.doc.plain_text_mode {
        s.doc.try_paste_plain(&format!("\n{link}\n")).is_ok()
    } else {
        s.doc.set_link(link).is_ok()
    };
    if !inserted {
        s.doc.set_selection(selection);
    }
    inserted
}

pub(super) fn upload(id: u64) {
    let Some(db) = crate::DB.with(|c| c.borrow().clone()) else {
        return;
    };
    let work = with_session(id, |s| {
        let r = s.file_link.as_mut()?;
        let file = r.file.take()?;
        r.uploading = true;
        r.prompt = i18n::tr(
            "Sign in to Microsoft to upload a private copy. You can cancel until sharing starts.",
        )
        .into();
        Some((s.account.clone(), r.readers.clone(), r.cancel.clone(), file))
    })
    .flatten();
    let Some((account, recipients, cancel, file)) = work else {
        return;
    };
    refresh_session(id);
    std::thread::spawn(move || {
        let _hold = db.holders.hold(crate::holders::Holder::BackgroundTask);
        let link = db
            .config(&account)
            .and_then(|config| {
                drive::share(
                    &config,
                    file.file,
                    file.size,
                    &file.name,
                    &recipients,
                    &cancel,
                    || begin_sharing(id, cancel.clone()),
                )
            })
            .ok();
        let _ = slint::invoke_from_event_loop(move || {
            with_session(id, |s| {
                if !s
                    .file_link
                    .as_ref()
                    .is_some_and(|r| Arc::ptr_eq(&r.cancel, &cancel))
                {
                    return;
                }
                s.file_link = None;
                let Some(link) = link else {
                    s.status=i18n::tr("OneDrive could not confirm restricted access. No link was inserted. Check the file in OneDrive.").into();
                    return;
                };
                if s.account != account
                    || readers(s).as_ref() != Some(&recipients)
                    || !insert_link(s, &link)
                {
                    s.status=i18n::tr("Access was granted, but the link could not be inserted. Manage access in OneDrive.").into();
                    return;
                }
                if !s.draft_base.is_object() {
                    s.draft_base = json!({});
                }
                s.draft_base["oneDriveLinks"][&link] = json!(recipients);
                s.sync_inline_pictures();
                s.mark_dirty();
                s.status =
                    i18n::tr("OneDrive link inserted. Manage or revoke access in OneDrive.").into();
                tracing::info!("Inserted restricted OneDrive link");
            });
            refresh_session(id);
        });
    });
}

impl DraftSession {
    /// Looks for the keys again when the recipients or the saved keys changed.
    pub(super) fn follow_protection(&mut self) {
        let mode = self.draft_base["mailProtection"].as_str();
        if !mode.is_some_and(|m| m.ends_with("encrypt")) {
            self.protection_seen = None;
            return;
        }
        let now = (self.chips_rev, protection::trust::generation());
        if self.protection_seen != Some(now) {
            self.note_protection();
            self.protection_seen = Some(now);
        }
    }

    /// Says which recipients of an encrypted message have no key saved. The
    /// right keys are found by address when the message is sent.
    pub(super) fn note_protection(&mut self) {
        self.protection_note.clear();
        let mode = self.draft_base["mailProtection"]
            .as_str()
            .unwrap_or_default();
        let to = json!({"to":self.combined_recipient(0),"cc":self.combined_recipient(1),"bcc":self.combined_recipient(2)});
        let (Some(store), Ok(people)) = (
            crate::DB.with(|c| c.borrow().clone()),
            protection::recipients(&to),
        ) else {
            return;
        };
        if !mode.ends_with("encrypt") || people.is_empty() {
            return;
        }
        let Ok(ring) = store.protection_keys(&self.account) else {
            return;
        };
        let missing = protection::trust::uncovered(&ring.0, &people, mode);
        tracing::info!(
            event = "protection.coverage",
            recipients = people.len(),
            missing = missing.len(),
            "Matched recipients with saved keys"
        );
        self.protection_note = if missing.is_empty() {
            i18n::tr("Bareed has a key for every recipient.").to_owned()
        } else {
            i18n::tr1(
                "No key is saved for: {}",
                &missing
                    .iter()
                    .map(|a| crate::bidi::safe_address(a))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        };
    }
}

pub(super) fn import(id: u64) {
    let Some(db) = crate::DB.with(|c| c.borrow().clone()) else {
        return;
    };
    let work = with_session(id, |s| {
        if s.is_locked() || !matches!(s.provider.as_str(), "imap" | "outlook") {
            return None;
        }
        let mut picker = rfd::AsyncFileDialog::new()
            .set_title(i18n::tr("Import trusted certificates and keys"))
            .add_filter(i18n::tr("Protection files"), &["crt", "key", "asc"]);
        if let Some(h) = s
            .window
            .as_ref()
            .map(|w| w.window().window_handle())
            .or_else(|| main_ui().map(|u| u.window().window_handle()))
        {
            picker = picker.set_parent(&h);
        }
        Some((
            s.account.clone(),
            s.account_gen,
            picker.pick_files(),
            Picking::begin(s),
        ))
    })
    .flatten();
    let Some((account, generation, picker, picking)) = work else {
        return;
    };
    std::thread::spawn(move || {
        let Some(files) = attachments::block_on(picker) else {
            return;
        };
        drop(picking);
        let paths = files.iter().map(|f| f.path().to_owned()).collect();
        let ok = db.import_protection(&account, paths).is_ok();
        let _ = slint::invoke_from_event_loop(move || {
            with_session(id, |s| {
                if s.account == account && s.account_gen == generation {
                    s.status = i18n::tr(if ok {
                        "Protection files saved for this account."
                    } else {
                        "Cannot import. Check the file format and mailbox name."
                    })
                    .into();
                    s.note_protection();
                }
            });
            refresh_session(id);
        });
    });
}

#[cfg(test)]
pub(super) fn review_for_test(s: &mut DraftSession) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    s.file_link = Some(Review {
        file: None,
        readers: readers(s).unwrap(),
        prompt: crate::bidi::safe_address("person@example.test"),
        uploading: false,
        sharing: false,
        cancel: cancel.clone(),
    });
    cancel
}
