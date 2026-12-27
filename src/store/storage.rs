//! Mailbox measurements, local archive imports and explicit retention policy.
use super::*;
use crate::i18n::tr;
fn folder(config: &Value, role: &str) -> String {
    config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["role"] == role || role == "trash" && v["role"] == "deleteditems")
        .map(|v| val(v, "/id"))
        .unwrap_or_default()
}
impl Store {
    pub(crate) fn visit_mail(
        &self,
        a: &str,
        mut visit: impl FnMut(&Value, String) -> Result<()>,
    ) -> Result<()> {
        let c = self.config(a)?;
        let mut names = std::collections::HashMap::new();
        let folders: std::collections::HashMap<_, _> = c["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| (val(f, "/id"), f))
            .collect();
        for (id, &f) in &folders {
            let mut name = val(f, "/name");
            if name.is_empty() {
                name = id.clone();
            }
            // Graph sends leaf names. IMAP already includes the full mailbox path.
            if c["provider"] == "outlook" {
                let mut parent = val(f, "/parentFolderId");
                let mut seen = BTreeSet::from([id.clone()]);
                while let Some(&ancestor) = folders.get(&parent) {
                    if !seen.insert(parent.clone()) || seen.len() > 32 {
                        return Err(tr("Folder access changed. Review again.").into());
                    }
                    name = format!("{}/{}", val(ancestor, "/name"), name);
                    parent = val(ancestor, "/parentFolderId");
                }
            }
            names.insert(id.clone(), name);
        }
        for r in self.rows(key(&["record", a, "Mail"])) {
            let v = self.unpack(&r?.1)?;
            if v["pendingPurge"].is_string() {
                continue;
            }
            let id = val(&v, "/folder");
            visit(&v, names.get(&id).cloned().unwrap_or(id))?;
        }
        Ok(())
    }
    pub(crate) fn storage_report(&self, a: &str) -> Result<Value> {
        let config = self.config(a)?;
        let mut sizes = std::collections::BTreeMap::<String, u64>::new();
        let mut total = 0u64;
        let mut estimates = 0;
        let mut names = std::collections::HashMap::new();
        self.visit_mail(a, |v, path| {
            names.insert(val(v, "/folder"), path);
            let mut size = crate::body_index::estimate_size(v);
            if !v["size"].is_u64() {
                for attachment in v["attachments"].as_array().into_iter().flatten() {
                    if !attachment["size"].is_u64() {
                        if let Some(encoded) = attachment["contentBytes"].as_str() {
                            let padding = encoded.len() - encoded.trim_end_matches('=').len();
                            let bytes = (encoded.len() / 4 * 3).saturating_sub(padding);
                            size = size.saturating_add(bytes as u64);
                        }
                    }
                }
            }
            estimates += usize::from(!v["size"].is_u64());
            total = total.saturating_add(size);
            let slot = sizes.entry(val(v, "/folder")).or_default();
            *slot = slot.saturating_add(size);
            Ok(())
        })?;
        let mut quota = config["quota"].as_u64();
        let mut folders = vec![];
        for f in config["folders"].as_array().into_iter().flatten() {
            let id = val(f, "/id");
            if f["role"] == "inbox" && quota.is_none() {
                quota = f["mailboxQuota"].as_u64();
            }
            let name = names.remove(&id).unwrap_or_else(|| val(f, "/name"));
            folders.push(json!({"id":id,"name":name,"bytes":sizes.remove(&id).unwrap_or_default(),"quota":f["quota"].as_u64()}));
        }
        for (name, size) in sizes {
            folders.push(json!({"id":name,"name":name,"bytes":size}));
        }
        tracing::debug!(
            event = "storage.measured",
            folders = folders.len(),
            estimates
        );
        Ok(
            json!({"panel":"storage","bytes":total,"estimates":estimates,"quota":quota,"folders":folders,"policy":self.policy(a)?}),
        )
    }
    pub(crate) fn import_archive(&self, fingerprint: &str, records: &[Value]) -> Result<()> {
        let id = format!("archive-{fingerprint}");
        let folders: Vec<_> = records
            .iter()
            .map(|v| val(v, "/folder"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|f| json!({"id":f,"name":f,"role":""}))
            .collect();
        let name = format!("{} · {}", tr("Local Archive"), &fingerprint[..8]);
        let config =
            json!({"id":id,"email":name,"provider":"local","archive":true,"folders":folders});
        self.retrying(|| {
            let tx = self.synced_tx();
            let k = key(&["account", &id]);
            if tx.get_for_update(&k, true)?.is_some() {
                return Err(tr("This archive is already imported.").into());
            }
            tx.put(k, self.pack(&config))?;
            self.sync_folder_tokens_in_tx(&tx, &id, None, &config["folders"], &[])?;
            let mut ctx = WriteBatchCtx::default();
            for record in records {
                self.write_mail_with(&tx, &id, &val(record, "/id"), None, record, &mut ctx)?;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)
        })
    }
    pub(crate) fn policy(&self, a: &str) -> Result<Value> {
        let saved = self.extra(a, "policy", "daily")?;
        Ok(if saved.is_null() {
            json!({"archive":0,"retain":0,"exit":false})
        } else {
            saved
        })
    }
    fn candidates(&self, a: &str, policy: &Value, now: i64) -> Result<(Vec<String>, Vec<String>)> {
        let config = self.config(a)?;
        let inbox = folder(&config, "inbox");
        let archive = folder(&config, "archive");
        let trash = folder(&config, "trash");
        let days = |key: &str| policy[key].as_i64().filter(|&v| (1..=36500).contains(&v));
        if days("archive").is_some() && (inbox.is_empty() || archive.is_empty())
            || days("retain").is_some() && (archive.is_empty() || trash.is_empty())
            || policy["exit"] == true && trash.is_empty()
        {
            return Err(tr("This mailbox has no matching destination folder").into());
        }
        let mut file = vec![];
        let mut expire = vec![];
        self.visit_mail(a, |v, _| {
            let received = received_micros(v) / 1_000_000;
            if received <= 0
                || v["flagged"] == true
                || v["flag"]["flagStatus"] == "flagged"
                || v["wakeAt"].is_number()
            {
                return Ok(());
            }
            let old = |key: &str| days(key).is_some_and(|n| received <= now - n * 86400);
            if v["folder"] == inbox && old("archive") {
                file.push(val(v, "/id"));
            } else if v["folder"] == archive && old("retain") {
                expire.push(val(v, "/id"));
            }
            Ok(())
        })?;
        Ok((file, expire))
    }
    pub(crate) fn retention_plan(&self, a: &str, policy: &Value, now: i64) -> Result<Value> {
        let (file, expire) = self.candidates(a, policy, now)?;
        let mut deleted = 0;
        if policy["exit"] == true {
            let cfg = self.config(a)?;
            let trash = folder(&cfg, "trash");
            let access = self.folder_access(a, &cfg, &trash)?;
            if access["empty"] != true || access["mode"] != "purge" {
                return Err(tr("Folder access changed. Review again.").into());
            }
            self.visit_mail(a, |v, _| {
                deleted += usize::from(v["folder"] == trash);
                Ok(())
            })?;
        }
        tracing::info!(
            event = "retention.preview",
            archive = file.len(),
            retain = expire.len(),
            deleted
        );
        Ok(
            json!({"panel":"policy","archive":file.len(),"retain":expire.len(),"deleted":deleted,"request":policy}),
        )
    }
    pub(crate) fn run_retention(&self, a: &str, now: i64) -> Result<()> {
        let _guard = self.lock_event(a, "retention");
        let mut policy = self.policy(a)?;
        if policy["last"]
            .as_i64()
            .is_some_and(|t| now.saturating_sub(t) < 86400)
            || policy["archive"] == 0 && policy["retain"] == 0
        {
            return Ok(());
        }
        let config = self.config(a)?;
        let (file, expire) = self.candidates(a, &policy, now)?;
        for (ids, source, target) in [(file, "inbox", "archive"), (expire, "archive", "trash")] {
            if ids.is_empty() {
                continue;
            }
            let from = folder(&config, source);
            for group in ids.chunks(200) {
                let (moved, _) = self.edit_mail(
                    a,
                    Some((&from, "")),
                    group,
                    &json!({"type":"move","value":folder(&config,target)}),
                    None,
                    undo_order(),
                )?;
                tracing::info!(event = "retention.moved", moved);
            }
        }
        policy["last"] = json!(now);
        self.put_extra(a, "policy", "daily", &policy)
    }
    /// Use the same checked, durable folder job as Empty Folder. Its provider
    /// changes can finish on reconnect. Never wait for a network at shutdown.
    pub(crate) fn cleanup_exit(&self) -> Result<()> {
        for account in self.accounts()? {
            let a = &account.id;
            if self.policy(a)?["exit"] != true {
                continue;
            }
            let trash = folder(&self.config(a)?, "trash");
            if trash.is_empty() {
                continue;
            }
            if self.queue_empty_trash(a, &trash).is_err() {
                tracing::warn!(event = "retention.cleanup_unavailable");
            }
        }
        Ok(())
    }
    fn queue_empty_trash(&self, a: &str, trash: &str) -> Result<()> {
        let snapshot = self.folder_snapshot(a)?;
        let request = json!({"folder":format!("provider:{trash}"),"incarnation":snapshot["incarnation"],"revision":snapshot["revision"],"offline":true,"expectedMode":"purge"});
        let mut event = self.start_folder(a, &request, false, || true)?;
        if event["phase"] == "confirm" {
            event = self.folder_command(a, &event, "folder-confirm")?;
            while event["more"] == true {
                event = self.folder_command(a, &event, "folder-step")?;
            }
            tracing::info!(
                event = "retention.exit",
                count = event["committed"].as_u64().unwrap_or_default()
            );
        }
        Ok(())
    }
}
