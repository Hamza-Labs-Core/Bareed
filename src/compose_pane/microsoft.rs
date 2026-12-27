use super::*;

impl DraftSession {
    // Insertion is explicit: quoted mail, pasted text and signatures never
    // silently add recipients. Preview uses only addresses still in To.
    pub(super) fn insert_mention(&mut self, input: &str) -> std::result::Result<(), &'static str> {
        let input = input.trim();
        let raw = input.strip_prefix('@').unwrap_or(input);
        let invalid = i18n::tr("Enter one email address.");
        let address = crate::provider::delivery::single(raw).ok_or(invalid)?;
        if self.provider != "outlook" || self.is_signature() || self.doc.is_composing() {
            return Err(invalid);
        }
        let key = recipient_identity(&address);
        if split_typed_recipients(&self.combined_recipient(2))
            .iter()
            .any(|entry| recipient_identity(entry) == key)
        {
            return Err(i18n::tr(
                "Remove this address from Bcc before mentioning it.",
            ));
        }
        self.doc.try_insert_text(&format!("@{address} "))?;
        self.sync_inline_pictures();
        self.commit_recipient_input(0);
        let added = !self.committed_recipients[0]
            .iter()
            .any(|entry| recipient_identity(entry) == key);
        if added {
            self.recipient_inputs[0] = address.clone();
            self.commit_recipient_input(0);
            if !self.draft_base.is_object() {
                self.draft_base = json!({})
            }
            let mut mentions = self.draft_base["mentionRecipients"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !mentions
                .iter()
                .filter_map(Value::as_str)
                .any(|s| recipient_identity(s) == key)
            {
                mentions.push(json!(address));
            }
            self.draft_base["mentionRecipients"] = json!(mentions);
        }
        self.mark_dirty();
        self.status = if added {
            i18n::tr1("Added to To: {}", &crate::bidi::safe_address(&address))
        } else {
            i18n::tr1("Already in To: {}", &crate::bidi::safe_address(&address))
        };
        tracing::debug!(added, "Inserted explicit compose mention");
        Ok(())
    }

    pub(super) fn mention_preview(&self) -> String {
        let Some(mentions) = self.draft_base["mentionRecipients"].as_array() else {
            return String::new();
        };
        let to = split_typed_recipients(&self.combined_recipient(0));
        let preview: Vec<_> = mentions
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| {
                to.iter()
                    .any(|entry| recipient_identity(entry) == recipient_identity(s))
            })
            .map(crate::bidi::safe_address)
            .collect();
        if preview.is_empty() {
            String::new()
        } else {
            i18n::tr1("Added to To: {}", &preview.join(", "))
        }
    }
}
