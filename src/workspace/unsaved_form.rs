//! Whether the open form, or the dialog of the categories, has changes that are saved
//! nowhere. A form that was opened and left as it was is never asked about.
use super::*;
use std::hash::{Hash, Hasher};

/// What Bareed does once nothing unsaved stands in the way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Leave {
    /// The window, the tray, the app menu or the keyboard closes Bareed.
    #[default]
    Close,
    /// A setup program waits to replace Bareed.
    Setup,
    /// Bareed restarts for its own update.
    Update,
    /// Bareed starts again with the mailbox in this folder.
    ChooseProfile(std::path::PathBuf),
    /// This account goes away, with its drafts.
    RemoveAccount(String),
    /// Only the open form or dialog closes.
    Form,
    /// Another category is edited in place of the one in the dialog.
    EditCategory(String),
}

impl Leave {
    /// The one account whose drafts are in question. None: all of them.
    pub fn account(&self) -> Option<&str> {
        match self {
            Leave::RemoveAccount(id) => Some(id),
            _ => None,
        }
    }
    /// Whether Bareed and its drafts stay open.
    pub fn stays_inside(&self) -> bool {
        matches!(self, Leave::Form | Leave::EditCategory(_))
    }
}

/// How the open form was when it was shown.
pub(super) struct FormBase {
    name: String,
    version: u64,
    /// A hash: what is typed can be a password.
    state: u64,
    /// The user changed something. Until then, what a form still loads is not a change.
    touched: bool,
}

impl Workspace {
    /// Before each piece of work: what is different since the last one came from the
    /// user, also where a field and the window share one property.
    pub fn before_work(&mut self, ui: &Desktop) {
        if ui.get_form().is_empty() || self.form_base.is_none() {
            return;
        }
        let state = self.form_state(ui);
        let version = self.form_version;
        if let Some(base) = self.form_base.as_mut() {
            if base.version == version && base.state != state {
                base.touched = true;
            }
        }
    }
    /// After each piece of work: a new form starts unchanged, and so does one that
    /// only finished loading. The next page of a changed form is still that form.
    pub fn after_work(&mut self, ui: &Desktop) {
        let name = ui.get_form();
        if name.is_empty() {
            self.form_base = None;
            return;
        }
        let version = self.form_version;
        if let Some(base) = self.form_base.as_mut() {
            if base.touched && base.name == name.as_str() {
                base.version = version;
                return;
            }
        }
        let state = self.form_state(ui);
        self.form_base = Some(FormBase {
            name: name.to_string(),
            version,
            state,
            touched: false,
        });
    }
    /// The user is changing the open form.
    pub fn form_edited(&mut self) {
        if let Some(base) = self.form_base.as_mut() {
            base.touched = true;
        }
    }
    /// The user chose an action of the open form that leaves it open.
    pub fn form_submitted(&mut self, action: &str) {
        match action {
            "Add" => self.form_edited(),
            "Load server version" => self.form_base = None,
            _ => {}
        }
    }
    /// Whether closing the open form or dialog now would lose something.
    pub fn form_changed(&self, ui: &Desktop) -> bool {
        if ui.get_cat_manage_open() {
            return self.category_changed(ui);
        }
        let name = ui.get_form();
        if name.is_empty() || name == UNSAVED_DRAFTS || name == "Exit Bareed?" {
            return false;
        }
        // A message waits behind this question.
        if name == "Recipient key changed" && self.proton_key_change_compose.is_some() {
            return true;
        }
        match &self.form_base {
            Some(base) => base.version != self.form_version || base.state != self.form_state(ui),
            None => !self.fields.is_empty() || ui.get_has_body(),
        }
    }
    fn category_changed(&self, ui: &Desktop) -> bool {
        let typed = ui.get_cat_edit_name();
        let name = typed.trim();
        let id = ui.get_cat_edit_id();
        let all = &self.current().categories;
        if id.is_empty() {
            // The name stays in the field after the category was created.
            return !name.is_empty() && !all.iter().any(|c| c.name.trim() == name);
        }
        let Some(cat) = all.iter().find(|c| c.id.as_str() == id.as_str()) else {
            return !name.is_empty();
        };
        let color = categories::preset(&cat.color)
            .map(|p| p.code)
            .unwrap_or("preset0");
        name != cat.name.trim() || ui.get_cat_edit_color().as_str() != color
    }
    /// Everything in the open form that its Save would keep.
    fn form_state(&self, ui: &Desktop) -> u64 {
        use slint::Model;
        let mut state = std::collections::hash_map::DefaultHasher::new();
        let page = |i: usize| {
            self.fields
                .get(i)
                .map(|f| f.value.to_string())
                .unwrap_or_default()
        };
        let junk = self
            .junk_edit
            .as_ref()
            .filter(|_| ui.get_form() == "Junk email")
            .and_then(
                |edit| match apply_junk_form_action(edit, "Save", &page(0), &page(1)) {
                    Ok(JunkFormOutcome::Save(senders, _)) => Some(senders),
                    _ => None,
                },
            );
        match junk {
            // The form shows one page of the lists at a time.
            Some(senders) => {
                senders.blocked.hash(&mut state);
                senders.safe.hash(&mut state);
            }
            None => {
                for f in &self.fields {
                    f.key.as_str().hash(&mut state);
                    canonical_field_value(f).hash(&mut state);
                }
            }
        }
        if ui.get_has_body() {
            ui.get_editor_body().as_str().hash(&mut state);
        }
        // Without fields these belong to a question, not to work.
        if !self.fields.is_empty() {
            (
                ui.get_form_check(),
                ui.get_rule_include_subfolders(),
                ui.get_rule_stop(),
                ui.get_rule_run_now(),
            )
                .hash(&mut state);
        }
        (&self.alias_edit, ui.get_alias_input().trim()).hash(&mut state);
        self.contact_photo_png.hash(&mut state);
        (self.compose_files.len(), self.compose_bytes).hash(&mut state);
        for chips in [ui.get_to_chips(), ui.get_cc_chips(), ui.get_bcc_chips()] {
            chips.row_count().hash(&mut state);
        }
        if let Some(s) = &self.sweep {
            (
                s.server_option,
                s.server_dest_index,
                s.match_domain,
                &s.folder_scope,
            )
                .hash(&mut state);
            (&s.keep_mode, &s.keep_n, &s.older_days, &s.local_action).hash(&mut state);
            (
                s.local_dest_index,
                s.always,
                s.update_chosen && s.update_existing,
            )
                .hash(&mut state);
        }
        state.finish()
    }
    /// The open form is still being saved while Bareed closes. True the first time:
    /// say so and wait. Closing again goes ahead.
    pub fn warn_exit_while_form_saves(&mut self) -> bool {
        let first = self.exit_warned != Some(self.form_version);
        self.exit_warned = Some(self.form_version);
        first
    }
    /// The next request to close is a first one: it warns, and does not go ahead.
    pub fn forget_exit_warning(&mut self) {
        self.exit_warned = None;
    }
    /// The dialog of the categories goes away and nothing takes its place.
    pub fn drop_category_dialog(&mut self, ui: &Desktop) {
        self.cancel_edit_category(ui);
        self.cancel_delete_category(ui);
        ui.set_cat_manage_open(false);
        ui.set_busy(false);
    }
    /// Asks whether to remove the account, once its drafts are saved or given up.
    pub fn ask_to_remove(&mut self, account: &str, ui: &Desktop) {
        let Some(acc) = self.accounts.iter().find(|a| a.id == account) else {
            return;
        };
        let (email, unsent) = (acc.email.clone(), acc.outbox_count);
        self.ask_remove_account(account, &email, unsent, ui);
    }
}
