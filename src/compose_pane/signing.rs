//! Signatures in the compose pane: put under a new message, changed while
//! writing, and written in the same editor as messages, in a window of their own.

use super::*;
use crate::rich_editor::blocks::same;
use crate::rich_editor::{Block, InlineStyle};
use crate::signature::{Compose, Picture, Saved, Writing, SEPARATOR};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::ops::Range;

/// In a draft's own values: the id of the signature being written, or empty for a new one.
const EDITS: &str = "signatureEdit";

thread_local! {
    static WRITING: RefCell<Writing> = RefCell::default();
}
/// How the user likes to write, as chosen in Settings.
pub fn writing() -> Writing {
    WRITING.with(|w| w.borrow().clone())
}
pub fn set_writing(writing: Writing) {
    WRITING.with(|w| *w.borrow_mut() = writing);
}
/// The font text typed on an empty line gets.
pub(super) fn typing_style() -> InlineStyle {
    let w = writing();
    InlineStyle {
        font_family: (!w.font.is_empty()).then_some(w.font),
        font_size: (w.size != 0).then_some(w.size),
        ..Default::default()
    }
}

/// The paragraphs of a signature, its "-- " line first.
fn blocks_of(saved: &Saved, plain: bool) -> Vec<Block> {
    let mut out = vec![Block::paragraph(SEPARATOR)];
    if plain || !saved.doc.is_object() {
        out.extend(saved.text.split('\n').map(Block::paragraph));
    } else {
        out.extend_from_slice(RichDocument::open_from_draft(&saved.text, &json!({"richDoc": saved.doc})).blocks());
    }
    out
}
/// Two empty lines to write in, the signature, then `body`: what
/// [`signature::place`] does for text alone.
fn opening(signature: Vec<Block>, body: &str) -> Vec<Block> {
    let mut out = vec![Block::default()];
    if !signature.is_empty() {
        out.push(Block::default());
        out.extend(signature);
        if !body.is_empty() {
            out.push(Block::default());
        }
    }
    if !body.is_empty() {
        out.extend(body.split('\n').map(Block::paragraph));
    }
    out
}
/// This message's own copy of the pictures `blocks` show. One that can't be
/// read is left out of the text too.
fn own_pictures(pictures: &[Picture], blocks: Vec<Block>) -> (Vec<Block>, Vec<SessionFile>) {
    let mut files: Vec<SessionFile> = Vec::new();
    let payload = ClipboardPayload { blocks, ..Default::default() }.with_remapped_pictures(|id| {
        let picture = pictures.iter().find(|p| p.id == id)?;
        let bytes = STANDARD.decode(&picture.data).ok()?;
        let (rgba, w, h) = decode_rgba_off_thread(&bytes)?;
        let picked = attachments::stage(&picture.name, bytes.clone());
        let id = picked.id.clone();
        files.push(SessionFile {
            id: id.clone(),
            name: picked.name.clone(),
            size: bytes.len() as u64,
            kind: AttachmentKind::InlineBody,
            picked: Some(picked),
            raw_bytes: Some(Arc::new(bytes)),
            preview: Some((Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h)), w, h)),
        });
        Some(id)
    });
    (payload.blocks, files)
}

/// What a message opens with.
pub struct Opening {
    pub body: String,
    pub files: Vec<SessionFile>,
}
/// Signs a message that is about to be written: `body` is what stands under
/// the signature. The formatted text goes into `draft`, its pictures into `files`.
pub fn open(kind: Compose, body: &str, signature: &Signature, draft: &mut Value) -> Opening {
    if kind == Compose::Draft {
        return Opening { body: body.to_owned(), files: vec![] };
    }
    let plain = writing().plain;
    if plain {
        draft["plainTextMode"] = json!(true);
    }
    let Some(saved) = signature.chosen(kind).filter(|s| !plain && s.doc.is_object()) else {
        return Opening { body: signature::place(kind, body, signature), files: vec![] };
    };
    let (blocks, files) = own_pictures(&saved.pictures, blocks_of(&saved, false));
    let doc = RichDocument::from_blocks(opening(blocks, body));
    doc.save_to_draft(draft);
    Opening { body: doc.to_plain_text(), files }
}

impl DraftSession {
    /// This is a signature being written, not a message.
    pub fn is_signature(&self) -> bool {
        self.draft_base[EDITS].is_string()
    }
    /// The account's signatures, for the list in the toolbar.
    pub(super) fn signatures(&self) -> Vec<Saved> {
        if self.is_signature() {
            return vec![];
        }
        self.accounts.iter().find(|a| a.id == self.account).map(|a| a.signature.all()).unwrap_or_default()
    }
    /// Where a signature of any of the accounts stands in the message, as it was put there.
    fn signature_at(&self) -> Option<Range<usize>> {
        self.accounts
            .iter()
            .flat_map(|a| a.signature.all())
            .flat_map(|s| [blocks_of(&s, false), blocks_of(&s, true)])
            .filter_map(|b| self.doc.find_blocks(&b))
            .max_by_key(|r| (r.start, r.len()))
    }
    /// Where a signature stands that is none of the accounts' any more: from
    /// its "-- " line to the end. Quoted text is not in this document.
    fn changed_signature_at(&self) -> Option<Range<usize>> {
        let blocks = self.doc.blocks();
        let start = blocks.iter().rposition(|b| b.text.trim_end() == SEPARATOR.trim_end())?;
        Some(start..blocks.len())
    }
    /// Before a signature changed in the message is replaced: selects what
    /// would go, and says that choosing again replaces it.
    pub(super) fn asks_to_replace_signature(&mut self) -> bool {
        let asked = self.replace_asked.take();
        if self.signature_at().is_some() {
            return false;
        }
        let Some(range) = self.changed_signature_at() else { return false };
        if asked == Some((self.doc.revision(), self.doc.selection)) {
            self.status.clear();
            return false;
        }
        let last = range.end - 1;
        let end = self.doc.blocks()[last].text.len();
        self.doc.set_selection(DocSelection { anchor: DocPos::new(range.start, 0), focus: DocPos::new(last, end) });
        self.replace_asked = Some((self.doc.revision(), self.doc.selection));
        self.status = i18n::tr("The signature was changed in this message. Choose again to replace the selected text.").to_owned();
        true
    }
    /// Nothing was written or formatted since the message was opened.
    pub(super) fn untouched(&self) -> bool {
        same(self.doc.blocks(), &self.initial_blocks)
    }
    /// Puts `saved` in place of the signature the message has, under the text
    /// if it has none, or takes the signature away. Changes nothing on an error.
    pub(super) fn put_signature(&mut self, saved: Option<&Saved>) -> std::result::Result<(), &'static str> {
        let untouched = self.untouched();
        let at = self.signature_at().or_else(|| self.changed_signature_at());
        // Text alone shows no pictures, and brings none along.
        let (blocks, files) = match saved {
            Some(s) => own_pictures(&s.pictures, blocks_of(s, self.doc.plain_text_mode)),
            None => (vec![], vec![]),
        };
        if self.files.len() + files.len() > attachments::MAX_FILES
            || self.bytes + files.iter().map(|f| f.size).sum::<u64>() > attachments::SEND_LIMIT
        {
            return Err("This picture would take the message past the attachment size limit.");
        }
        let count = self.doc.blocks().len();
        // Only the empty lines and the signature: start again, with nothing to undo.
        let blank = self.doc.blocks()[..at.as_ref().map_or(count, |r| r.start)].iter().all(|b| b.text.is_empty())
            && at.as_ref().is_none_or(|r| r.end == count);
        if untouched && blank && self.draft_id.is_none() {
            let blocks = opening(blocks, "");
            let bytes = blocks.iter().map(|b| b.text.len()).sum::<usize>() + blocks.len() - 1;
            RichDocument::check_projected_size(blocks.len(), bytes)?;
            let old = std::mem::replace(&mut self.doc, RichDocument::from_blocks(blocks));
            self.doc.default_rtl = old.default_rtl;
            self.doc.default_style = old.default_style;
            self.doc.plain_text_mode = old.plain_text_mode;
            // The new document counts its changes from 0 again.
            self.last_layout_rev = u64::MAX;
            self.cached_a11y_rev = u64::MAX;
        } else {
            match at {
                Some(range) => self.doc.replace_blocks(range, blocks)?,
                None if blocks.is_empty() => {}
                None => {
                    let mut blocks = blocks;
                    if self.doc.blocks().last().is_some_and(|b| !b.text.is_empty()) {
                        blocks.insert(0, Block::default());
                    }
                    self.doc.replace_blocks(count..count, blocks)?;
                }
            }
        }
        for f in files {
            if let Some((_, w, h)) = &f.preview {
                self.picture_sizes.insert(f.id.clone(), (*w, *h));
            }
            self.vault_seq += 1;
            self.picture_vault.insert(f.id.clone(), (self.vault_seq, f.clone()));
            self.files.push(f);
        }
        self.files_rev = self.files_rev.wrapping_add(1);
        self.sync_inline_pictures();
        self.bytes = self.files.iter().map(|f| f.size).sum();
        if untouched && self.draft_id.is_none() {
            self.initial_blocks = self.doc.blocks().to_vec();
            self.initial_body = self.doc.to_plain_text();
        } else {
            self.mark_dirty();
        }
        Ok(())
    }
    /// Which of an account's signatures this message has. Replies keep their
    /// account, so only mail forwarded as files is not new here.
    pub(super) fn signed_as(&self) -> Compose {
        let forwards = ["attachedMessage", "attachedMessages"].iter().any(|k| !self.draft_base[*k].is_null());
        if forwards { Compose::Forward } else { Compose::New }
    }
    /// The signature for the account `next`, when the message is to change with
    /// it: not when the user took the signature away or wrote over it.
    pub(super) fn signature_follows(&self) -> bool {
        if self.signature_at().is_some() {
            return true;
        }
        if self.unsigned || self.changed_signature_at().is_some() {
            return false;
        }
        let had = self
            .accounts
            .iter()
            .find(|a| a.id == self.account)
            .is_some_and(|a| a.signature.chosen(self.signed_as()).is_some());
        !had || self.untouched()
    }

    /// The request that saves this signature.
    fn signature_job(&mut self) -> std::result::Result<Value, &'static str> {
        self.sync_inline_pictures();
        let mut pictures = vec![];
        let mut size = 0;
        let shown = self.doc.pictures();
        for f in self.files.iter().filter(|f| shown.contains(&f.id) && !self.doc.plain_text_mode) {
            let raw = f.raw_bytes.as_ref().map(|b| b.as_slice()).or(f.picked.as_ref().map(|p| p.bytes.as_slice()));
            let raw = raw.unwrap_or_default();
            size += raw.len();
            pictures.push(Picture { id: f.id.clone(), name: f.name.clone(), data: STANDARD.encode(raw) });
        }
        if size > signature::MAX_PICTURES {
            return Err(signature::too_large());
        }
        let mut kept = json!({});
        self.doc.save_to_draft(&mut kept);
        let text = self.doc.to_plain_text();
        let simple: Vec<Block> = text.split('\n').map(Block::paragraph).collect();
        if self.doc.plain_text_mode || same(self.doc.blocks(), &simple) {
            kept["richDoc"] = Value::Null;
        }
        Ok(json!({"op":"signature","body":{"save":{
            "id": self.draft_base[EDITS], "name": self.subject, "text": text,
            "doc": kept["richDoc"], "pictures": pictures,
        }}}))
    }
}

/// Saves the signature written in session `id`, and closes its window when asked.
pub(super) fn save(id: u64, close: bool) {
    let job = with_session(id, |s| {
        if s.lifecycle.has_active_io() {
            if close && s.lifecycle.close_after_running_save() {
                s.discard_confirm = false;
            }
            return None;
        }
        if s.attaching > 0 {
            s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
            return None;
        }
        if s.doc.is_composing() {
            s.doc.ime_cancel();
        }
        let req = match s.signature_job() {
            Ok(req) => req,
            Err(why) => {
                s.status = why.to_owned();
                return None;
            }
        };
        let (account, gen) = (s.account.clone(), s.account_gen);
        if !s.lifecycle.begin_save(false, account.clone(), gen, vec![], close) {
            return None;
        }
        s.autosave_note = i18n::tr("Saving…").to_owned();
        s.discard_confirm = false;
        Some((account, req, s.held_files()))
    })
    .flatten();
    refresh_session(id);
    if let Some((account, req, files)) = job {
        run_job(id, account, req, files, false);
    }
}

/// Opens the editor for `saved`, or for a new signature, in a window of its own.
pub fn edit(
    account: &crate::store::Account,
    saved: Option<Saved>,
    provider: pictures::ReceivingProvider,
    workspace: Option<&crate::workspace::Workspace>,
) -> u64 {
    let saved = saved.unwrap_or_default();
    let open = SESSIONS.with(|s| {
        let list = s.borrow();
        let same = |d: &&DraftSession| d.account == account.id && d.draft_base[EDITS] == saved.id.as_str();
        list.iter().find(|d| !saved.id.is_empty() && same(d)).map(|d| d.id)
    });
    if let Some(id) = open {
        with_session(id, |s| s.window.as_ref().map(|w| w.show()));
        return id;
    }
    let mut blocks = blocks_of(&saved, false);
    blocks.remove(0);
    let (blocks, files) = own_pictures(&saved.pictures, blocks);
    let mut draft_base = json!({(EDITS): saved.id});
    let doc = RichDocument::from_blocks(blocks);
    doc.save_to_draft(&mut draft_base);
    open_draft(
        DraftInit {
            account: account.id.clone(),
            account_label: crate::bidi::safe_address(&account.email),
            provider: account.provider.clone(),
            accounts: vec![],
            can_switch_account: false,
            draft_id: None,
            draft_base,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: saved.name,
            body: doc.to_plain_text(),
            has_quote: false,
            quote_summary: String::new(),
            delivery_note: String::new(),
            initial_status: String::new(),
            files,
            default_rtl: i18n::is_rtl(),
            prefilled_init: ComposePrefilledInit::None,
            receiving_provider: provider,
            restored_schedule: None,
        },
        workspace,
    )
}
