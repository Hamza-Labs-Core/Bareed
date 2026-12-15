//! Exact-address postings. Keys contain a domain-separated HMAC, never a mailbox.
use super::*;

#[derive(Default)]
pub(crate) struct History {
    pub count: usize,
    pub first: String,
    pub messages: Vec<Value>,
    pub files: Vec<Value>,
    pub inbound: Option<Value>,
}

impl Store {
    pub(crate) fn person_contact(&self, account: &str, address: &str) -> Result<Value> {
        self.ensure_contact_index()?;
        for scope in [account, crate::calendar::LOCAL] {
            if let Some((k, _)) = self
                .rows(key(&[
                    "contact",
                    scope,
                    &self.contact_tag(&address.to_lowercase()),
                ]))
                .next()
                .transpose()?
            {
                if let Some(id) = split_key(&k).get(3) {
                    if let Some(mut v) =
                        self.record_if_present(scope, "people", &String::from_utf8_lossy(id))?
                    {
                        v["scope"] = json!(scope);
                        return Ok(v);
                    }
                }
            }
        }
        Ok(Value::Null)
    }

    pub(super) fn person_keys(&self, account: &str, id: &str, m: &Value) -> Vec<Vec<u8>> {
        let sender = val(m, "/from/emailAddress/address").trim().to_lowercase();
        let mut addresses = BTreeSet::from([sender.clone()]);
        for k in ["toRecipients", "ccRecipients", "bccRecipients"] {
            for r in m[k].as_array().into_iter().flatten() {
                addresses.insert(val(r, "/emailAddress/address").trim().to_lowercase());
            }
        }
        let stamp = sort_key(received_micros(m));
        let mut keys = vec![];
        for address in addresses
            .into_iter()
            .filter(|a| !a.is_empty() && a.len() <= 320)
        {
            let tag = self.keyed_tag(b"person", &address);
            for (kind, include) in [
                ("all", true),
                ("from", address == sender),
                // A signature logo is not a file anyone looks for.
                (
                    "file",
                    m["attachments"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|f| crate::pictures::inline_id(f).is_none())),
                ),
            ] {
                if include {
                    keys.push(key(&["person", account, &tag, kind, &stamp, id]));
                }
            }
        }
        keys
    }

    pub(super) fn flush_people(&self, tx: &Tx, ctx: &mut WriteBatchCtx) -> Result<()> {
        let mut deltas = std::collections::BTreeMap::<Vec<u8>, i64>::new();
        for (k, value) in std::mem::take(&mut ctx.person_posts) {
            let parts = split_key(&k);
            if parts[3] == b"all" {
                // Locked, so two writers of one posting count it once.
                let existed = tx.get_for_update(&k, true)?.is_some();
                let delta = i64::from(value.is_some()) - i64::from(existed);
                if delta != 0 {
                    let counter = key(&[
                        "person",
                        std::str::from_utf8(parts[1])?,
                        std::str::from_utf8(parts[2])?,
                        "count",
                    ]);
                    *deltas.entry(counter).or_default() += delta;
                }
            }
            if let Some(v) = value {
                tx.put(k, v)?;
            } else {
                tx.delete(k)?;
            }
        }
        for (k, delta) in deltas {
            let old = tx
                .get_for_update(&k, true)?
                .map(|v| self.unpack(&v))
                .transpose()?
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if old + delta <= 0 {
                tx.delete(k)?;
            } else {
                tx.put(k, self.pack(&json!(old + delta)))?;
            }
        }
        Ok(())
    }

    pub(crate) fn person_history(&self, account: &str, address: &str) -> Result<History> {
        let tag = self.keyed_tag(b"person", &address.trim().to_lowercase());
        let prefix = |kind: &str| key(&["person", account, &tag, kind]);
        let mut history = History::default();
        let snapshot = self.db.snapshot();
        history.count = snapshot
            .get(prefix("count"))?
            .map(|v| self.unpack(&v))
            .transpose()?
            .and_then(|v| v.as_u64())
            .unwrap_or_default() as usize;
        // Both ends of the range are direct seeks, even for a 50k-message sender.
        for (mode, limit) in [(IteratorMode::Start, 5), (IteratorMode::End, 1)] {
            let mut opts = ReadOptions::default();
            opts.set_iterate_range(rocksdb::PrefixRange(prefix("all")));
            for row in snapshot.iterator_opt(mode, opts).take(limit) {
                let (_, brief) = row?;
                if let Some(raw) = snapshot.get(&brief)? {
                    let mut item = self.unpack(&raw)?;
                    if limit == 1 {
                        history.first = val(&item, "/date");
                        break;
                    }
                    item["account"] = json!(account);
                    item["stamp"] = json!(DateTime::parse_from_rfc3339(&val(&item, "/date"))
                        .map_or(0, |d| d.timestamp_micros()));
                    history.messages.push(item);
                }
            }
        }
        // The same snapshot as the count, so the card never shows a file or a
        // sender check for a message its count and list do not include.
        for kind in ["from", "file"] {
            let mut opts = ReadOptions::default();
            opts.set_iterate_range(rocksdb::PrefixRange(prefix(kind)));
            // Bounded: a posting left by a message without files costs one read.
            for row in snapshot
                .iterator_opt(IteratorMode::Start, opts)
                .take(if kind == "from" { 1 } else { 64 })
            {
                let (k, _) = row?;
                let parts = split_key(&k);
                let Some(id) = parts.get(5) else { continue };
                let id = String::from_utf8_lossy(id);
                let Some(raw) = snapshot.get(Self::record_key(account, "Mail", &id))? else {
                    continue;
                };
                let mut msg = self.unpack(&raw)?;
                let stamp = received_micros(&msg);
                if kind == "from" {
                    msg["stamp"] = json!(stamp);
                    history.inbound = Some(msg);
                } else {
                    for file in crate::attachments::summary(&msg["attachments"])
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|f| f["inline"] != true)
                        .take(5 - history.files.len())
                    {
                        history.files.push(json!({"id":id,"account":account,"file":file["id"],"name":file["name"],"size":file["size"],"date":msg["receivedDateTime"],"stamp":stamp}));
                    }
                    if history.files.len() == 5 {
                        break;
                    }
                }
            }
        }
        Ok(history)
    }
}
