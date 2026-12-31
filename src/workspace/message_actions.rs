//! A context menu owns its target and its recent-folder IDs until dismissal.
use super::*;
use crate::i18n;

#[derive(PartialEq)]
pub(super) struct Menu {
    account: String,
    index: usize,
    card: bool,
    row: Entry,
    messages: Vec<String>,
    roots: Vec<String>,
    branches: Vec<(&'static str, Vec<String>)>,
    recent: Vec<(String, String)>,
}

impl Menu {
    fn push(&mut self, group: &'static str, item: &str) {
        if group.is_empty() {
            self.roots.push(item.into());
            return;
        }
        if let Some((_, children)) = self.branches.iter_mut().find(|(name, _)| *name == group) {
            children.push(item.into());
        } else {
            self.roots.push(group.into());
            self.branches.push((group, vec![item.into()]));
        }
    }

    fn contains(&self, item: &str) -> bool {
        self.branches
            .iter()
            .any(|(_, items)| items.iter().any(|s| s == item))
            || (self.roots.iter().any(|s| s == item)
                && !self.branches.iter().any(|(g, _)| *g == item))
    }
}

impl Workspace {
    fn message_menu(&self, index: usize, card: bool) -> Option<Menu> {
        if self.section != "Mail" || !self.connected() || self.loading.rows_stale() {
            return None;
        }
        let row = if card {
            let m = self.thread.get(index)?;
            Entry {
                id: val(m, "/id"),
                folder: val(m, "/folder"),
                child: true,
                conversation: self.thread_tag.clone(),
                address: val(m, "/address"),
                sender_name: val(m, "/sender"),
                unread: m["read"] != true,
                flagged: m["flagged"] == true,
                pinned: m["pinned"] == true,
                ..Default::default()
            }
        } else {
            self.entries.get(index)?.clone()
        };
        if row.id.is_empty() {
            return None;
        }
        let multi = !card && self.is_row_selected(index) && !self.extra_rows.is_empty();
        let messages = if multi {
            self.list_target()?.messages
        } else {
            vec![row.id.clone()]
        };
        let folder = self.row_folder(&row);
        let mut menu = Menu {
            account: self.current().id.clone(),
            index,
            card,
            row: row.clone(),
            messages,
            roots: vec![],
            branches: vec![],
            recent: vec![],
        };
        if !card && self.elsewhere(index) {
            menu.push("", "Open in new window");
            return Some(menu);
        }
        for item in self.message_items(&row, multi) {
            match item {
                "Trash" if self.role("trash").is_none() => continue,
                "Archive" if !matches!(archive_action(self.current(), folder), Ok(Some(_))) => {
                    continue;
                }
                "Junk" if self.role(crate::junk::ROLE).is_none() => continue,
                "Not junk" if self.role("inbox").is_none() => continue,
                "Delete permanently" if card => continue,
                "Move" => {
                    if self.destinations("Move").is_empty() {
                        continue;
                    }
                    menu.push(">file", item);
                    for f in self.recent_folders().into_iter().filter(|f| f.0 != folder) {
                        let name = crate::bidi::safe_identity(&crate::i18n::format_folder_name(
                            &f.0, &f.1, &f.2,
                        ));
                        menu.push(">file", &format!("Recent {}", menu.recent.len()));
                        menu.recent.push((f.0.clone(), name));
                    }
                }
                "Trash" | "Archive" | "Copy to" | "Delete permanently" => menu.push(">file", item),
                "Flag" | "Unflag" => {
                    for command in [
                        "Flag today",
                        "Flag tomorrow",
                        "Flag this week",
                        "Flag next week",
                        "Flag no date",
                        "Flag custom",
                        "Mark complete",
                        "Clear flag",
                    ] {
                        menu.push(">flag", command);
                    }
                }
                "Snooze" => {
                    for command in ["Tomorrow 08:00", "Monday 08:00", "Snooze"] {
                        menu.push(">later", command);
                    }
                }
                "Sweep" | "Create rule from this message" => menu.push(">rules", item),
                finding::FROM_SENDER | finding::RELATED => menu.push(">find", item),
                "Junk" | "Not junk" | "Block sender" | "Unblock sender" | "Report phishing" => {
                    menu.push(">sender", item)
                }
                "Print" | "View message source" => menu.push(">read", item),
                _ => menu.push("", item),
            }
        }
        if !multi {
            if crate::junk::RawSender::new(&row.address)
                .trust_address()
                .is_some()
            {
                menu.push(">sender", "Never block sender");
            }
            if !self.in_virtual_folder()
                && !is_virtual_folder(folder, &self.current().folders)
                && !self.folder_is_trash(folder)
                && self.role("trash").is_some()
            {
                menu.push(">rules", "Ignore conversation");
            }
            if self.in_inbox() && folder == self.folder {
                for command in [
                    "Move to Focused",
                    "Move to Other",
                    "Always move to Focused",
                    "Always move to Other",
                ] {
                    if !command.starts_with("Always") || !row.address.trim().is_empty() {
                        menu.push(">focus", command);
                    }
                }
            }
            for command in [
                "Message details",
                "Export message",
                "Export as Markdown",
                "Export as mbox",
                "Reading window",
                "Focused reading",
            ] {
                menu.push(">read", command);
            }
            if !card && row.id == self.selected_id && self.can_recall() {
                menu.push(">read", "Recall message");
            }
        } else {
            menu.push(">read", "Export as mbox");
        }
        Some(menu)
    }

    pub fn begin_message_menu(
        &mut self,
        index: usize,
        card: bool,
        ui: &Desktop,
    ) -> ModelRc<SharedString> {
        self.action_menu = self.message_menu(index, card);
        if !card && matches!(self.section.as_str(), "Rules" | "People" | "Tasks") {
            return strings(&self.row_context(index));
        }
        let Some(menu) = &self.action_menu else {
            return Default::default();
        };
        tracing::debug!(
            card,
            groups = menu.branches.len(),
            "Opened contextual message actions"
        );
        ui.set_message_recents(model(
            menu.recent
                .iter()
                .map(|(_, s)| SharedString::from(s.as_str()))
                .collect(),
        ));
        model(
            menu.roots
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect(),
        )
    }

    pub fn message_children(&self, group: &str) -> ModelRc<SharedString> {
        self.action_menu
            .as_ref()
            .and_then(|m| m.branches.iter().find(|(g, _)| *g == group))
            .map(|(_, items)| {
                model(
                    items
                        .iter()
                        .map(|s| SharedString::from(s.as_str()))
                        .chain([SharedString::from("<back")])
                        .collect(),
                )
            })
            .unwrap_or_default()
    }

    pub fn take_message_action(
        &mut self,
        i: usize,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        if matches!(self.section.as_str(), "Rules" | "People" | "Tasks") {
            return self.row_command(i, action, ui);
        }
        let Some(menu) = self.action_menu.take() else {
            return Ok(None);
        };
        if i != menu.index
            || !menu.contains(action)
            || self.message_menu(i, menu.card).as_ref() != Some(&menu)
        {
            tracing::warn!(card = menu.card, "Discarded stale message action");
            return Err(i18n::tr("The message menu changed. Open it again.").into());
        }
        tracing::info!(
            card = menu.card,
            count = menu.messages.len(),
            "Taking contextual message action"
        );
        if action == "Open in new window" {
            if menu.card {
                let target = crate::message_window::Target {
                    account: menu.account,
                    id: menu.row.id,
                    thread: menu.row.conversation,
                };
                crate::message_window::open(ui, target)?;
            } else {
                self.detach_row(i, ui)?;
            }
            return Ok(None);
        }
        let row = &menu.row;
        let source = self.row_folder(row).to_owned();
        let multi = !menu.card && self.is_row_selected(i) && !self.extra_rows.is_empty();
        self.open_intent = None;
        let target = if multi {
            self.list_target()
        } else {
            list_target(
                "Mail",
                std::slice::from_ref(row),
                &row.id,
                row.child,
                &self.selected_id,
                &self.selected,
            )
        }
        .ok_or(i18n::tr("Select an item first."))?;
        if let Some(n) = action
            .strip_prefix("Recent ")
            .and_then(|s| s.parse::<usize>().ok())
        {
            let (id, _) = menu
                .recent
                .get(n)
                .ok_or(i18n::tr("Folder is no longer available."))?;
            return Ok(Some(target.job(&source, move_action(self.current(), id))));
        }
        match action {
            "Move to Focused"
            | "Move to Other"
            | "Always move to Focused"
            | "Always move to Other" => {
                let tab = if action.ends_with("Focused") {
                    crate::focused::FOCUSED
                } else {
                    crate::focused::OTHER
                };
                if action.starts_with("Always") {
                    return Ok(Some(
                        json!({"op":"classification-override","body":{"address":row.address,"name":row.sender_name,"classifyAs":tab,"folder":source}}),
                    ));
                }
                return Ok(Some(
                    target.job(&source, json!({"type":"classify","value":tab})),
                ));
            }
            "Recall message" => return self.command(action, ui),
            "Export as mbox" => {
                if !multi && row.id == self.selected_id {
                    security::allow(&self.selected, action)?;
                }
                return Ok(Some(organizer::request(
                    &menu.account,
                    json!({"action": "transfer", "format": "mbox", "messages": target.messages}),
                )));
            }
            "Ignore conversation" => {
                let trash = self
                    .role("trash")
                    .ok_or(i18n::tr("This mailbox has no Trash folder."))?;
                self.dialog(ui, action, vec![], None, &["Cancel", "Ignore"]);
                self.draft_base = json!({"op":"ignore-conversation","id":row.id,"body":{"folder":source,"trash":trash}});
                ui.set_status(i18n::tr("Move this conversation in this folder and future Inbox replies to Trash? You can disable the rule in Rules.").into());
                return Ok(None);
            }
            _ => {}
        }
        if !menu.card {
            return self.dispatch_row(i, action, ui);
        }
        self.card_action(row, &source, target, action, ui)
    }

    fn card_action(
        &mut self,
        row: &Entry,
        source: &str,
        target: ListTarget,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        let id = &row.id;
        let change = match action {
            "Mark read" | "Mark unread" | "Pin" | "Unpin" => json!({"type":action.to_lowercase()}),
            "Archive" => archive_action(self.current(), source)?
                .ok_or(i18n::tr("This message is already in All Mail."))?,
            "Trash" => {
                json!({"type":"move","value":self.role("trash").ok_or(i18n::tr("This mailbox has no Trash folder."))?})
            }
            "Junk" => crate::junk::move_to(
                &self
                    .role(crate::junk::ROLE)
                    .ok_or(i18n::tr("This mailbox has no Junk folder."))?,
                Some("junk"),
            ),
            "Not junk" => {
                json!({"type":"move","value":self.role("inbox").ok_or(i18n::tr("This mailbox has no inbox."))?,"report":"notJunk"})
            }
            "Flag custom" => {
                self.dialog(
                    ui,
                    action,
                    vec![field(
                        "Due date (YYYY-MM-DD)",
                        Local::now().date_naive().to_string(),
                    )],
                    None,
                    &["Cancel", "Flag"],
                );
                self.draft_base = target.job(source, Value::Null);
                return Ok(None);
            }
            "Mark complete" | "Clear flag" | "Flag today" | "Flag tomorrow" | "Flag this week"
            | "Flag next week" | "Flag no date" => {
                follow_up(action, Local::now().date_naive(), None)?
            }
            "Move" | "Copy to" => {
                let pairs: Vec<_> = self
                    .destinations(action)
                    .into_iter()
                    .filter(|f| action != "Move" || f.0 != source)
                    .map(|f| {
                        (
                            f.0.clone(),
                            crate::i18n::format_folder_name(&f.0, &f.1, &f.2),
                        )
                    })
                    .collect();
                if pairs.is_empty() {
                    return Err(i18n::tr("No folders available").into());
                }
                self.dialog(
                    ui,
                    action,
                    vec![choose_mapped("Folder", &pairs)],
                    None,
                    &["Cancel", "Apply"],
                );
                self.draft_base = json!({"id":id,"cardId":id});
                return Ok(None);
            }
            "Snooze" => {
                self.dialog(
                    ui,
                    action,
                    time_fields(&Value::Null),
                    None,
                    &["Cancel", "Confirm"],
                );
                self.draft_base = json!({"op":"snooze","id":id,"at":null});
                return Ok(None);
            }
            "Unsnooze" => return Ok(Some(json!({"op":"wake","id":id}))),
            "Tomorrow 08:00" | "Monday 08:00" => {
                return Ok(Some(
                    json!({"op":"snooze","id":id,"at":chosen_time(action,"")?}),
                ));
            }
            finding::FROM_SENDER | finding::RELATED => {
                self.find_related_message(id, &row.address, action, ui)?;
                return Ok(None);
            }
            "Reply" | "Reply all" | "Forward" | "Categorize" => {
                self.clear_extra_rows(ui);
                self.focus = id.clone();
                self.focus_open = true;
                self.open_intent = Some(OpenIntent {
                    child: true,
                    action: Some(action.into()),
                    ..OpenIntent::open(id.clone())
                });
                if !self.reload_open_detail(ui)? {
                    self.open_intent = None;
                    return Err(i18n::tr("Select an available message first.").into());
                }
                return Ok(None);
            }
            _ => {
                self.open_intent = Some(OpenIntent {
                    child: true,
                    action: Some(action.into()),
                    captured_ids: vec![id.clone()],
                    captured_folder: source.into(),
                    preserve_open: true,
                    ..OpenIntent::open(id.clone())
                });
                let token = self.reader.request(crate::reader::Query::PeekDetail {
                    account: self.current().id.clone(),
                    id: id.clone(),
                });
                self.loading.detail_asked(token);
                return Ok(None);
            }
        };
        if change["lookupInbox"] == true {
            return Ok(Some(json!({"op":"archive-inbox","messages":[id]})));
        }
        Ok(Some(target.job(source, change)))
    }
}

pub(super) fn read_window(record: &Value, action: &str, ui: &Desktop) -> Result<()> {
    let reader =
        crate::MessageReader::new().map_err(|_| i18n::tr("Could not open the reading window."))?;
    let body = val(record, "/body/content");
    let text = if val(record, "/body/contentType").eq_ignore_ascii_case("html") {
        crate::rich::plain(&body)
    } else {
        body
    };
    reader.set_subject(crate::bidi::safe_identity(&val(record, "/subject")).into());
    reader
        .set_sender(crate::bidi::safe_identity(&val(record, "/from/emailAddress/address")).into());
    reader.set_body(crate::bidi::strip_bidi_controls(&text).into());
    reader.set_focused_reading(action == "Focused reading");
    reader.set_rtl(ui.get_rtl());
    reader
        .show()
        .map_err(|_| i18n::tr("Could not open the reading window."))?;
    ui.set_status(i18n::tr("Opened the reading window.").into());
    Ok(())
}
