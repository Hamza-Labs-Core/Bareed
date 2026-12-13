use super::*;
use std::collections::{HashMap, HashSet};

fn address(a: &Value) -> Value {
    json!({"emailAddress":{"name":a["Name"],"address":a["Address"]}})
}
fn metadata(m: &Value, folders: &[Value], labels: &[Value]) -> Result<Value> {
    let ids = list(m, "LabelIDs")?;
    let has = |id: &str| ids.iter().any(|l| l == id);
    let folder = folders
        .iter()
        .find(|f| f["role"] != "starred" && ids.contains(&f["id"]))
        .ok_or("Unknown Proton folder.")?;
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
        chrono::DateTime::from_timestamp(m["Time"].as_i64().ok_or("Missing message time.")?, 0)
            .ok_or("Invalid message date.")?;
    Ok(
        json!({"remote":required(m,"/ID")?,"folder":folder["id"],"subject":m["Subject"],"conversationId":m["ConversationID"],
 "from":address(&m["Sender"]),"toRecipients":recipients("ToList"),"ccRecipients":recipients("CCList"),"bccRecipients":recipients("BCCList"),
 "receivedDateTime":at.to_rfc3339(),"isRead":!yes(&m["Unread"]),"isDraft":has("8")||has("1"),
 "flagged":has("10"),"categories":categories,
 "hasAttachments":m["NumAttachments"].as_u64().unwrap_or(0)>0,"protonBody":true}),
    )
}
impl Client {
    // Restrict permanent deletion to messages still in Spam or Trash on the
    // server. Snapshot all IDs before deleting so paging cannot skip rows.
    pub(super) fn purge(&self, folder: &str, one: Option<&str>) -> Result<()> {
        if !matches!(folder, "3" | "4") {
            return Err("Only Trash or Spam can be emptied.".into());
        }
        let mut ids = HashSet::new();
        for page in 0.. {
            let result = self.request(
                "LIST",
                "/mail/v4/messages",
                json!({"LabelID":folder,"Page":page,"PageSize":100,"Sort":"ID"}),
            )?;
            let messages = list(&result, "Messages")?;
            if yes(&result["Stale"]) {
                return Err("Mailbox changed. Refresh before deleting.".into());
            }
            let before = ids.len();
            for message in messages {
                if list(message, "LabelIDs")?.iter().any(|id| id == folder) {
                    ids.insert(required(message, "/ID")?);
                }
            }
            if messages.len() < 100 || one.is_some_and(|id| ids.contains(id)) {
                break;
            }
            if before == ids.len() {
                return Err("Proton repeated a message page.".into());
            }
        }
        if let Some(id) = one {
            if !ids.contains(id) {
                return Err("This message has moved. Refresh first.".into());
            }
            ids.retain(|s| s == id);
        }
        for batch in ids.into_iter().collect::<Vec<_>>().chunks(100) {
            let res = self.request("PUT", "/mail/v4/messages/delete", json!({"IDs":batch}))?;
            if res["Responses"]
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i["Response"]["Code"] != 1000))
            {
                return Err("Proton could not delete every message.".into());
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
            folders.push(json!({"id":id,"name":name,"role":role}))
        }
        for f in list(&self.get("/core/v4/labels?Type=3")?, "Labels")? {
            let name = f["Path"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(f["Name"].as_str().unwrap_or_default());
            folders.push(json!({"id":required(f,"/ID")?,"name":name,"role":""}))
        }
        folders.push(json!({"id":"5","name":"All Mail","role":"all"}));
        Ok((
            folders,
            list(&self.get("/core/v4/labels?Type=1")?, "Labels")?.to_vec(),
        ))
    }
    pub(super) fn sync(&self, io: &mut Io, cursors: &Value) -> Result<()> {
        let (folders, labels) = self.labels()?;
        io.emit(&json!({"folders":folders}))?;
        let categories = labels
            .iter()
            .map(|l| json!({"id":l["ID"],"displayName":l["Name"],"color":"none"}))
            .collect::<Vec<_>>();
        io.emit(&json!({"masterCategories":categories}))?;
        let mut cursor = val(cursors, "/proton");
        let mut reset = false;
        loop {
            if cursor.is_empty() {
                cursor = required(&self.get("/core/v4/events/latest")?, "/EventID")?;
                let mut seen = HashSet::new();
                let mut by_folder: HashMap<String, Vec<String>> = HashMap::new();
                for fid in folders
                    .iter()
                    .map(|f| &f["id"])
                    .chain(labels.iter().map(|l| &l["ID"]))
                {
                    let mut prev = String::new();
                    for page in 0.. {
                        let result = self.request(
                            "LIST",
                            "/mail/v4/messages",
                            json!({"Page":page,"PageSize":100,"LabelID":fid,"Sort":"ID","Desc":0}),
                        )?;
                        if yes(&result["Stale"]) {
                            return Err(
                                "Proton's message list changed during sync. Refresh to retry."
                                    .into(),
                            );
                        }
                        let items = list(&result, "Messages")?;
                        for item in items {
                            let id = required(item, "/ID")?;
                            if !seen.insert(id.clone()) {
                                continue;
                            }
                            let msg = metadata(item, &folders, &labels)?;
                            by_folder
                                .entry(required(&msg, "/folder")?)
                                .or_default()
                                .push(id);
                            io.emit(&json!({"message":msg,"incoming":msg["folder"]=="0"}))?;
                        }
                        if items.len() < 100 {
                            break;
                        }
                        let last = required(&items[99], "/ID")?;
                        if last == prev {
                            return Err("Proton repeated a message page.".into());
                        }
                        prev = last;
                    }
                }
                for folder in &folders {
                    let id = val(folder, "/id");
                    io.emit(&json!({"protonSnapshot":id,"seen":by_folder.remove(&id).unwrap_or_default()}))?;
                }
                io.emit(&json!({"cursor":"proton","value":cursor}))?;
            }
            let event = self.get(&format!("/core/v4/events/{}", quote(&cursor)))?;
            if event["Refresh"].as_u64().unwrap_or(0) & 1 != 0 {
                if reset {
                    return Err("Proton repeatedly requested a mailbox rebuild.".into());
                }
                reset = true;
                cursor.clear();
                continue;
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
                if !item["LabelIDs"].is_array() || !item["Time"].is_number() {
                    item =
                        self.get(&format!("/mail/v4/messages/{}", quote(&id)))?["Message"].take();
                }
                let mut msg = metadata(&item, &folders, &labels)?;
                // Message updates can replace the encrypted draft body and files.
                if change["Action"] == 2 {
                    for field in [
                        "body",
                        "html",
                        "pictureHtml",
                        "attachments",
                        "protonSignature",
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
                return Err("Proton event cursor did not advance.".into());
            }
            cursor = next;
            io.emit(&json!({"cursor":"proton","value":cursor}))?;
            if !yes(&event["More"]) {
                return io.emit(&json!({"ok":true}));
            }
        }
    }
    pub(super) fn apply(&self, id: &str, a: &Value) -> Result<Value> {
        let kind = val(a, "/type");
        let mut label = val(a, "/value");
        let mut body = json!({"IDs":[id]});
        let action = match kind.as_str() {
            "mark read" => "read",
            "mark unread" => "unread",
            "delete" => "delete",
            "move" | "flag" | "unflag" | "categorize" | "uncategorize" => {
                if matches!(kind.as_str(), "flag" | "unflag") {
                    label = "10".into()
                }
                if matches!(kind.as_str(), "categorize" | "uncategorize") {
                    let labels = self.get("/core/v4/labels?Type=1")?;
                    label = if let Some(l) = list(&labels, "Labels")?
                        .iter()
                        .find(|l| crate::categories::same_name(&val(l, "/Name"), &label))
                    {
                        required(l, "/ID")?
                    } else if kind == "uncategorize" {
                        return Ok(json!({"remote":id}));
                    } else {
                        required(
                            &self.request(
                                "POST",
                                "/core/v4/labels",
                                json!({"Name":label,"Type":1,"Color":"#808080"}),
                            )?,
                            "/Label/ID",
                        )?
                    };
                }
                body["LabelID"] = json!(label);
                if matches!(kind.as_str(), "unflag" | "uncategorize") {
                    "unlabel"
                } else {
                    "label"
                }
            }
            _ => return Err("Unsupported Proton action.".into()),
        };
        let result = self.request("PUT", &format!("/mail/v4/messages/{action}"), body)?;
        if result["Responses"]
            .as_array()
            .is_some_and(|r| r.iter().any(|v| v["Response"]["Code"] != 1000))
        {
            return Err("Proton rejected this change.".into());
        }
        Ok(json!({"remote":id}))
    }
}
