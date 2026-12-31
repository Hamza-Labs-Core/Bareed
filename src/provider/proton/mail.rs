use super::*;
use std::collections::HashSet;

fn address(a: &Value) -> Value {
    json!({"emailAddress":{"name":a["Name"],"address":a["Address"]}})
}
fn metadata(m: &Value, folders: &[Value], labels: &[Value]) -> Result<Value> {
    let ids = list(m, "LabelIDs")?;
    let has = |id: &str| ids.iter().any(|l| l == id);
    let folder = folders
        .iter()
        .filter(|f| f["id"] == "5" || (f["role"] != "starred" && ids.contains(&f["id"])))
        .min_by_key(|f| match f["id"].as_str() {
            Some("3") => 0,
            Some("4") => 1,
            Some("6") => 3,
            Some("0") => 4,
            Some("7") => 5,
            Some("8") => 6,
            Some("5") => 7,
            _ => 2,
        })
        .ok_or(crate::i18n::tr("Unknown Proton folder."))?;
    let recipients = |key: &str| {
        m[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(address)
            .collect::<Vec<_>>()
    };
    let categories = labels
        .iter()
        .filter(|l| ids.contains(&l["ID"]))
        .map(|l| &l["Name"])
        .collect::<Vec<_>>();
    let at =
        chrono::DateTime::from_timestamp(m["Time"].as_i64().ok_or(crate::i18n::tr("Missing message time."))?, 0)
            .ok_or(crate::i18n::tr("Invalid message date."))?;
    let out = json!({"size":m["Size"],"remote":required(m,"/ID")?,"folder":folder["id"],"subject":m["Subject"],"conversationId":m["ConversationID"],
 "from":address(&m["Sender"]),"toRecipients":recipients("ToList"),"ccRecipients":recipients("CCList"),"bccRecipients":recipients("BCCList"),
 "receivedDateTime":at.to_rfc3339(),"isRead":!yes(&m["Unread"]),"isDraft":has("8")||has("1"),
 "isJunk":m["SpamScore"].as_i64().is_some_and(|s| s >= 100),
 "protonSent":has("7"),"protonDraftFolder":has("8"),"flagged":has("10"),"categories":categories,
 "hasAttachments":m["NumAttachments"].as_u64().unwrap_or(0)>0,"protonBody":true});
    Ok(out)
}
fn next_endpoint(items: &[Value], endpoints: &mut HashSet<String>) -> Result<String> {
    if items.len() >= 100 {
        let end = required(&items[items.len() - 1], "/ID")?;
        if !endpoints.insert(end.clone()) {
            return Err(crate::i18n::tr("Proton repeated a message page.").into());
        }
        return Ok(end);
    }
    Ok(String::new())
}

impl Client {
    fn page(&self, folder: &str, end: &str) -> Result<Value> {
        let mut query = json!({"LabelID":folder,"Sort":"ID","Desc":1,"PageSize":100});
        if !end.is_empty() {
            query["EndID"] = json!(end);
        }
        for _ in 0..3 {
            let page = self.request("LIST", "/mail/v4/messages", query.clone())?;
            if !yes(&page["Stale"]) {
                return Ok(page);
            }
        }
        Err(crate::i18n::tr("Proton repeatedly returned a stale message page.").into())
    }
    /// The newest messages the server finds. It has bodies only encrypted, so
    /// it looks at senders, recipients and subjects.
    pub(super) fn search_online(&self, io: &mut Io, data: &Value) -> Result<()> {
        use crate::provider::online;
        let only = match online::scope(&data["config"]["folders"], &data["folders"]) {
            Ok(only) => only,
            Err(why) => return io.emit(&why.answer()),
        };
        let Some(mut query) = online::proton(&data["ask"]) else {
            return io.emit(&online::Unable::Body.answer());
        };
        // All Mail, when every folder was asked for.
        let mut places = only.unwrap_or_else(|| vec!["5".into()]);
        let mut more = places.len() > online::FOLDERS;
        places.truncate(online::FOLDERS);
        let share = (online::HITS / places.len().max(1)).max(5);
        query["Sort"] = json!("Time");
        query["Desc"] = json!(1);
        query["Page"] = json!(0);
        query["PageSize"] = json!(share);
        let mut items: Vec<Value> = vec![];
        for place in places {
            query["LabelID"] = json!(place);
            let page = self.request("LIST", "/mail/v4/messages", query.clone())?;
            let found = list(&page, "Messages")?;
            more |= page["Total"].as_u64().unwrap_or(0) > found.len() as u64;
            items.extend(found.iter().cloned());
        }
        let ids: Vec<String> = items.iter().map(|m| val(m, "/ID")).collect();
        let wanted = online::missing(io, &ids)?;
        let mut catalogue = self.labels()?;
        for item in items.iter().filter(|m| wanted.contains(&val(m, "/ID"))) {
            let msg = self.describe(io, item, &mut catalogue)?;
            io.emit(&json!({"message": msg}))?;
        }
        io.emit(&json!({"ok":true,"more":more}))
    }
    // Restrict permanent deletion to messages still in Spam or Trash on the
    // server. Snapshot all IDs before deleting so paging cannot skip rows.
    pub(super) fn purge(&self, folder: &str, one: Option<&str>) -> Result<()> {
        if !matches!(folder, "3" | "4") {
            return Err(crate::i18n::tr("Only Trash or Spam can be emptied.").into());
        }
        let mut ids = HashSet::new();
        let mut end = String::new();
        loop {
            let result = self.page(folder, &end)?;
            let messages = list(&result, "Messages")?;
            let before = ids.len();
            for message in messages {
                if list(message, "LabelIDs")?.iter().any(|id| id == folder) {
                    ids.insert(required(message, "/ID")?);
                }
            }
            if messages.len() < 100 || one.is_some_and(|id| ids.contains(id)) {
                break;
            }
            end = required(&messages[messages.len() - 1], "/ID")?;
            if before == ids.len() {
                return Err(crate::i18n::tr("Proton repeated a message page.").into());
            }
        }
        if let Some(id) = one {
            if !ids.contains(id) {
                return Err(crate::i18n::tr("This message has moved. Refresh first.").into());
            }
            ids.retain(|s| s == id);
        }
        for batch in ids.into_iter().collect::<Vec<_>>().chunks(100) {
            let res = self.request(
                "PUT",
                "/mail/v4/messages/delete",
                json!({"IDs":batch,"CurrentLabelID":folder}),
            )?;
            if res["Responses"]
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i["Response"]["Code"] != 1000))
            {
                return Err(crate::i18n::tr("Proton could not delete every message.").into());
            }
        }
        Ok(())
    }
    pub(super) fn labels(&self) -> Result<(Vec<Value>, Vec<Value>)> {
        let mut folders = vec![];
        for (id, name, role) in [
            ("0", "Inbox", "inbox"),
            ("8", "Drafts", "drafts"),
            ("7", "Sent", "sent"),
            ("6", "Archive", "archive"),
            ("4", "Spam", "junk"),
            ("3", "Trash", "trash"),
            ("10", "Starred", "starred"),
        ] {
            folders.push(json!({"id":id,"name":name,"role":role,"roleSource":"provider"}))
        }
        for f in list(&self.get("/core/v4/labels?Type=3")?, "Labels")? {
            let name = f["Path"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(f["Name"].as_str().unwrap_or_default());
            folders.push(json!({"id":required(f,"/ID")?,"name":name,"role":"",
                "parentFolderId":f["ParentID"].as_str().unwrap_or("")}))
        }
        folders.push(json!({"id":"5","name":"All Mail","role":"all","roleSource":"provider"}));
        Ok((
            folders,
            list(&self.get("/core/v4/labels?Type=1")?, "Labels")?.to_vec(),
        ))
    }
    fn catalogue(&self, io: &mut Io) -> Result<(Vec<Value>, Vec<Value>)> {
        let (folders, labels) = self.labels()?;
        io.emit(&json!({"folders":folders}))?;
        let categories = labels
            .iter()
            .map(|l| json!({"id":l["ID"],"displayName":l["Name"],"color":l["Color"]}))
            .collect::<Vec<_>>();
        io.emit(&json!({"masterCategories":categories}))?;
        Ok((folders, labels))
    }
    /// Refreshes Proton active mailbox addresses from `/core/v4/addresses` and emits a
    /// replacement `providerAliases` snapshot (never touching manual user `aliases`).
    /// On error, emits `providerAliasesAttemptedAt` so subsequent syncs back off for 24h
    /// without clearing existing `providerAliases`.
    fn emit_provider_aliases(&self, io: &mut Io) -> Result<()> {
        let now_ts = chrono::Utc::now().timestamp();
        let Ok(all) = self.get("/core/v4/addresses") else {
            return io.emit(&json!({"providerAliasesAttemptedAt": now_ts}));
        };
        let mut aliases: Vec<String> = Vec::new();
        let mut names = json!({});
        for a in all["Addresses"].as_array().into_iter().flatten() {
            let addr = val(a, "/Email");
            if a["Status"] == 1
                && !addr.is_empty()
                && crate::avatar::address_photo_eligible(&addr)
            {
                if let Some(norm) = crate::junk::normalize_address(&addr) {
                    // Only an address that may send is offered in From.
                    if yes(&a["Send"]) {
                        names[&norm] = json!(val(a, "/DisplayName"));
                    }
                    if !aliases.contains(&norm) {
                        aliases.push(norm);
                    }
                }
            }
        }
        io.emit(&json!({
            "providerAliases": aliases,
            "aliasNames": names,
            "providerAliasesFetchedAt": now_ts,
        }))
    }
    fn describe(
        &self,
        io: &mut Io,
        item: &Value,
        catalogue: &mut (Vec<Value>, Vec<Value>),
    ) -> Result<Value> {
        if list(item, "LabelIDs")?.iter().any(|id| {
            !catalogue.0.iter().any(|f| f["id"] == *id)
                && !catalogue.1.iter().any(|l| l["ID"] == *id)
                && !matches!(
                    id.as_str(),
                    Some("1" | "2" | "9" | "11" | "12" | "13" | "14" | "15" | "16")
                )
        }) {
            *catalogue = self.catalogue(io)?;
        }
        metadata(item, &catalogue.0, &catalogue.1)
    }
    pub(super) fn sync(&self, io: &mut Io, cursors: &Value, config: &Value) -> Result<()> {
        let mut catalogue = self.catalogue(io)?;
        let mut cursor = val(cursors, "/proton");
        let mut reset = false;
        let last_aliases_at = config["providerAliasesFetchedAt"].as_i64().unwrap_or(0);
        let now_ts = chrono::Utc::now().timestamp();
        let mut aliases_refreshed = false;
        if last_aliases_at <= 0 || last_aliases_at > now_ts || now_ts - last_aliases_at >= 86_400 {
            let _ = self.emit_provider_aliases(io);
            aliases_refreshed = true;
        }
        loop {
            if cursor.is_empty() {
                // Keep the event anchor from before the first page so changes
                // made while offline are replayed after the snapshot.
                let saved = &cursors["proton"];
                let resume = !reset && saved["anchor"].is_string();
                let mut start = 0;
                let mut prev = String::new();
                let mut count = 0;
                if resume {
                    cursor = required(saved, "/anchor")?;
                    start = saved["index"].as_u64().unwrap_or_default() as usize;
                    prev = val(saved, "/end");
                    count = saved["count"].as_u64().unwrap_or_default();
                } else {
                    cursor = required(&self.get("/core/v4/events/latest")?, "/EventID")?;
                }
                io.emit(&json!({"begin":"proton","full":true,"resume":resume,"count":count}))?;
                for (index, fid) in ["5", "3", "4"].into_iter().enumerate().skip(start) {
                    let mut endpoints = HashSet::from([prev.clone()]);
                    loop {
                        let result = self.page(fid, &prev)?;
                        let items = list(&result, "Messages")?;
                        prev = next_endpoint(items, &mut endpoints)?;
                        for item in items {
                            let msg = self.describe(io, item, &mut catalogue)?;
                            io.emit(&json!({"message":msg,"incoming":msg["folder"]=="0"}))?;
                        }
                        count += items.len() as u64;
                        let more = !prev.is_empty();
                        io.emit(&json!({"cursor":"proton","value":{"anchor":cursor,
                            "index":if more {index} else {index+1},"end":prev,"count":count}}))?;
                        if !more { break; }
                    }
                }
                io.emit(&json!({"protonSnapshotComplete":true}))?;
                io.emit(&json!({"cursor":"proton","value":cursor}))?;
            }
            let event = self.get(&format!("/core/v4/events/{}", quote(&cursor)))?;
            if event["Refresh"].as_u64().unwrap_or(0) & 1 != 0 {
                if reset {
                    return Err(crate::i18n::tr("Proton repeatedly requested a mailbox rebuild.").into());
                }
                catalogue = self.catalogue(io)?;
                if !aliases_refreshed {
                    let _ = self.emit_provider_aliases(io);
                    aliases_refreshed = true;
                }
                reset = true;
                cursor.clear();
                continue;
            }
            if event["Labels"].as_array().is_some_and(|l| !l.is_empty()) {
                catalogue = self.catalogue(io)?;
            }
            if !aliases_refreshed
                && event["Addresses"].as_array().is_some_and(|a| !a.is_empty())
            {
                let _ = self.emit_provider_aliases(io);
                aliases_refreshed = true;
            }
            for change in event["Messages"].as_array().into_iter().flatten() {
                let id = required(change, "/ID")?;
                if change["Action"] == 0 {
                    io.emit(&json!({"protonRemoved":id}))?;
                    continue;
                }
                let mut item = change["Message"].clone();
                if item.is_object() && !item["ID"].is_string() {
                    item["ID"] = json!(id);
                }
                if matches!(change["Action"].as_u64(), Some(2 | 3))
                    || !item["LabelIDs"].is_array()
                    || !item["Time"].is_number()
                {
                    let (status, data) = self.raw(
                        "GET",
                        &format!("/mail/v4/messages/{}", quote(&id)),
                        "application/json",
                        &[],
                    )?;
                    if status == 404
                        || (status == 422
                            && serde_json::from_slice::<Value>(&data)
                                .is_ok_and(|v| v["Code"] == 2501))
                    {
                        io.emit(&json!({"protonRemoved":id}))?;
                        continue;
                    }
                    item = self.parse(status, &data)?["Message"].take();
                    if item["ID"] != id
                        || !item["Subject"].is_string()
                        || !item["Sender"].is_object()
                    {
                        return Err(crate::i18n::tr("Incomplete Proton message.").into());
                    }
                }
                let mut msg = self.describe(io, &item, &mut catalogue)?;
                // Message updates can replace the encrypted draft body and files.
                if change["Action"] == 2 {
                    for field in [
                        "body",
                        "html",
                        "pictureHtml",
                        "attachments",
                        "attachmentsSkipped",
                        "protonRefused",
                        "protonSignature",
                        "authHeaders",
                        "authResults",
                        "spamFlag",
                        "exchangeScl",
                        "pathHints",
                        "policyEvidenceVersion",
                    ] {
                        msg[field] = Value::Null;
                    }
                }
                io.emit(
                    &json!({"message":msg,"incoming":change["Action"]==1 && msg["folder"]=="0"}),
                )?;
            }
            let next = required(&event, "/EventID")?;
            if next == cursor && yes(&event["More"]) {
                return Err(crate::i18n::tr("Proton event cursor did not advance.").into());
            }
            cursor = next;
            io.emit(&json!({"cursor":"proton","value":cursor}))?;
            if !yes(&event["More"]) {
                return io.emit(&json!({"ok":true}));
            }
        }
    }
    pub(super) fn locate(&self, id: &str) -> Result<Value> {
        let (status, data) = self.raw(
            "GET",
            &format!("/mail/v4/messages/{}", quote(id)),
            "application/json",
            &[],
        )?;
        if status == 404
            || (status == 422
                && serde_json::from_slice::<Value>(&data).is_ok_and(|v| v["Code"] == 2501))
        {
            return Ok(json!({"gone": true}));
        }
        let item = self.parse(status, &data)?["Message"].take();
        let valid_unread = matches!(item.get("Unread"), Some(Value::Bool(_)))
            || matches!(item["Unread"].as_u64(), Some(0 | 1));
        let valid_labels = item["LabelIDs"].as_array().is_some_and(|ids| {
            !ids.is_empty() && ids.iter().all(|l| l.as_str().is_some_and(|s| !s.is_empty()))
        });
        if item["ID"] != id || !valid_labels || !valid_unread || !item["Time"].is_number() {
            return Ok(json!({"unsure": "Proton returned an incomplete message state."}));
        }
        let (folders, labels) = self.labels()?;
        let ids = list(&item, "LabelIDs")?;
        if !ids
            .iter()
            .any(|l| folders.iter().any(|f| f["role"] != "starred" && f["id"] == *l))
        {
            return Ok(json!({"unsure": "Proton returned an unknown folder state."}));
        }
        let msg = metadata(&item, &folders, &labels)?;
        Ok(json!({
            "remote": msg["remote"],
            "folder": msg["folder"],
            "isRead": msg["isRead"],
            "flagged": msg["flagged"],
            "categories": msg["categories"],
        }))
    }
    // Only label requests in the mutation queue have a retry budget. Keep
    // other uses of the labels API and transport failures on their own paths.
    fn queue_label(&self, method: &str, path: &str, body: Value) -> Result<Value> {
        let bytes = Zeroizing::new(if body.is_null() { vec![] } else { serde_json::to_vec(&body)? });
        let (status, data) = self.raw(method, path, "application/json", &bytes)?;
        if matches!(status, 400 | 403 | 409 | 422) {
            tracing::warn!(status, "Proton refused queued label lookup or creation");
            return Err(super::super::QueueRefusal.into());
        }
        self.parse(status, &data)
    }

    pub(super) fn apply(&self, id: &str, a: &Value) -> Result<Value> {
        let kind = val(a, "/type");
        let mut label = val(a, "/value");
        let mut body = json!({"IDs":[id]});
        let action = match kind.as_str() {
            "mark read" => "read",
            "mark unread" => "unread",
            "delete" => {
                body["LabelID"] = json!("3");
                "label"
            }
            "move" | "flag" | "unflag" | "categorize" | "uncategorize" => {
                if matches!(kind.as_str(), "flag" | "unflag") {
                    label = "10".into()
                }
                if matches!(kind.as_str(), "categorize" | "uncategorize") {
                    let labels = self.queue_label("GET", "/core/v4/labels?Type=1", Value::Null)?;
                    label = if let Some(l) = list(&labels, "Labels")?
                        .iter()
                        .find(|l| crate::categories::same_name(&val(l, "/Name"), &label))
                    {
                        required(l, "/ID")?
                    } else if kind == "uncategorize" {
                        return Ok(json!({"remote":id}));
                    } else {
                        required(
                            &self.queue_label(
                                "POST",
                                "/core/v4/labels",
                                json!({"Name":label,"Type":1,"Color":"#808080"}),
                            )?,
                            "/Label/ID",
                        )?
                    };
                }
                if label.is_empty() {
                    return Err(super::super::Refused("Missing Proton folder or label.".into()).into());
                }
                body["LabelID"] = json!(label);
                if matches!(kind.as_str(), "unflag" | "uncategorize") {
                    "unlabel"
                } else {
                    "label"
                }
            }
            _ => return Err(super::super::Refused("Unsupported Proton action.".into()).into()),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&body)?);
        let (status, data) = self.raw(
            "PUT",
            &format!("/mail/v4/messages/{action}"),
            "application/json",
            &bytes,
        )?;
        let parsed: Value = serde_json::from_slice(&data).unwrap_or_default();
        if status == 404 || (status == 422 && parsed["Code"] == 2501) {
            return Err(super::super::Gone("Proton message not found.".into()).into());
        }
        if status == 403 {
            return Err(super::super::QueueRefusal.into());
        }
        if matches!(status, 400 | 409 | 422)
            && !matches!(parsed["Code"].as_u64(), Some(5001..=5003))
        {
            return Err(super::super::Refused(format!(
                "Proton rejected the request (HTTP {status}, code {}).",
                parsed["Code"]
            ))
            .into());
        }
        let result = self.parse(status, &data)?;
        if let Some(bad) = result["Responses"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|v| v["Response"]["Code"] != 1000)
        {
            if bad["Response"]["Code"] == 2501 {
                return Err(super::super::Gone("Proton message not found.".into()).into());
            }
            return Err(super::super::Refused(
                bad["Response"]["Error"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(crate::i18n::tr("Proton rejected this change."))
                    .to_owned(),
            )
            .into());
        }
        Ok(json!({"remote":id}))
    }
}

#[test]
fn primary_and_secondary_memberships() {
    let folders = ["5", "8", "7", "0", "6", "custom", "4", "3"].map(|id| json!({"id":id}));
    for (labels, folder) in [
        (json!(["7", "6"]), "6"),
        (json!(["0", "7"]), "0"),
        (json!(["0", "7", "custom", "4", "3"]), "3"),
        (json!(["12", "16", "2"]), "5"),
    ] {
        let result =
            metadata(&json!({"ID":"m","Time":1,"LabelIDs":labels}), &folders, &[]).unwrap();
        assert_eq!(result["folder"], folder);
    }
}

#[test]
fn oversized_pages_advance_to_last_id_and_reject_cycles() {
    let mut endpoints = HashSet::new();
    let mut page = vec![json!({"ID":"a"}); 100];
    page.push(json!({"ID":"b"}));
    assert_eq!(next_endpoint(&page, &mut endpoints).unwrap(), "b");
    assert_eq!(next_endpoint(&page[..100], &mut endpoints).unwrap(), "a");
    assert!(next_endpoint(&page, &mut endpoints).is_err());
    assert_eq!(next_endpoint(&page[..99], &mut endpoints).unwrap(), "");
}
