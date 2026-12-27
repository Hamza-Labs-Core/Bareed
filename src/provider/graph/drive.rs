//! A fresh OneDrive item, then direct read grants for the reviewed addresses.
//! Its webUrl confers no access by itself. There is no anonymous or organization
//! link and no invitation email. Never pass a Graph token to the upload host.
use super::{Env, Graph, UPLOAD_CHUNK, quote};
use crate::{Result, provider::oauth, store::val};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
mod tests;

const FAILED: &str = "OneDrive could not confirm restricted access. No link was inserted. Check the file in OneDrive.";

fn restricted(page: &Value, readers: &BTreeSet<String>, owner: &str) -> bool {
    if owner.is_empty() || !page["@odata.nextLink"].is_null() {
        return false;
    }
    let Some(permissions) = page["value"].as_array() else {
        return false;
    };
    let mut found = BTreeSet::new();
    for grant in permissions {
        if [
            "link",
            "grantedToIdentities",
            "grantedToIdentitiesV2",
            "error",
        ]
        .iter()
        .any(|k| !grant[*k].is_null())
        {
            return false;
        }
        let principal = if grant["grantedToV2"].is_object() {
            &grant["grantedToV2"]
        } else {
            &grant["grantedTo"]
        };
        if !principal["group"].is_null()
            || !principal["siteGroup"].is_null()
            || !principal["application"].is_null()
        {
            return false;
        }
        if grant["roles"] == json!(["owner"]) && principal["user"]["id"] == owner {
            continue;
        }
        if grant["roles"] != json!(["read"]) {
            return false;
        }
        let Some(email) = principal["user"]["email"]
            .as_str()
            .or(principal["siteUser"]["email"].as_str())
        else {
            return false;
        };
        if principal["siteUser"]["email"]
            .as_str()
            .is_some_and(|address| !email.eq_ignore_ascii_case(address))
        {
            return false;
        }
        found.insert(email.to_ascii_lowercase());
    }
    &found == readers
}

pub fn share(
    config: &Value,
    file: File,
    size: u64,
    name: &str,
    readers: &BTreeSet<String>,
    cancel: &AtomicBool,
    authorize: impl FnOnce() -> bool,
) -> Result<String> {
    if config["provider"] != "outlook"
        || val(config, "/homeId").is_empty()
        || cancel.load(Ordering::Acquire)
    {
        return Err(FAILED.into());
    }
    let env = Env::default();
    // Incremental, interactive permission for this operation only. The mail
    // token remains unchanged. Verify the account before opening a session.
    let options = json!({"provider":"outlook","driveConsent":true,"clientId":config["clientId"],
        "loginHint":config["email"],"expectedHomeId":config["homeId"]});
    let grant = oauth::browser_grant(&options, &env, || cancel.load(Ordering::Acquire))?;
    if cancel.load(Ordering::Acquire) {
        return Err(FAILED.into());
    }
    let signed = oauth::sign_in(&options, &env, grant)?;
    if !val(&signed, "/oauth/scope")
        .split_ascii_whitespace()
        .any(|s| s.eq_ignore_ascii_case("Files.ReadWrite"))
    {
        return Err(FAILED.into());
    }
    let graph = Graph::with_timeout(&val(&signed, "/oauth/accessToken"), &env, 90);
    graph.upload_link(file, size, name, readers, cancel, authorize)
}

impl Graph {
    fn upload_link(
        &self,
        mut file: File,
        size: u64,
        name: &str,
        readers: &BTreeSet<String>,
        cancel: &AtomicBool,
        authorize: impl FnOnce() -> bool,
    ) -> Result<String> {
        let stopped = || cancel.load(Ordering::Acquire);
        if stopped()
            || size <= crate::attachments::SEND_LIMIT
            || file.metadata()?.len() != size
            || readers.is_empty()
        {
            return Err(FAILED.into());
        }
        let unique = format!(
            "{}-{}",
            uuid::Uuid::new_v4().simple(),
            crate::attachments::safe_name(name)
        );
        let session = self.req(
            "POST",
            &format!("/me/drive/root:/{}:/createUploadSession", quote(&unique)),
            &[],
            Some(&json!({"item":{"@microsoft.graph.conflictBehavior":"fail","name":unique}})),
        )?;
        let upload = val(&session, "/uploadUrl");
        let parsed = url::Url::parse(&upload)?;
        if !(parsed.scheme() == "https"
            || (cfg!(test) && upload.starts_with(&format!("{}/", self.base))))
        {
            return Err(FAILED.into());
        }
        tracing::info!("Started private OneDrive upload");
        let result = (|| -> Result<Value> {
            let mut chunk = vec![0; UPLOAD_CHUNK];
            let mut offset = 0;
            while offset < size {
                if stopped() {
                    return Err(FAILED.into());
                }
                let n = (size - offset).min(UPLOAD_CHUNK as u64) as usize;
                file.read_exact(&mut chunk[..n])?;
                if stopped() {
                    return Err(FAILED.into());
                }
                let end = offset + n as u64;
                let mut res = self
                    .agent
                    .put(&upload)
                    .header(
                        "Content-Range",
                        &format!("bytes {offset}-{}/{size}", end - 1),
                    )
                    .content_type("application/octet-stream")
                    .send(&chunk[..n])?;
                let status = res.status().as_u16();
                let reply: Value = serde_json::from_slice(
                    &res.body_mut().with_config().limit(1 << 20).read_to_vec()?,
                )?;
                if end == size && status == 201 {
                    return Ok(reply);
                }
                if status != 202 || reply["nextExpectedRanges"] != json!([format!("{end}-")]) {
                    return Err(FAILED.into());
                }
                offset = end;
            }
            Err(FAILED.into())
        })();
        let item = match result {
            Ok(item) => item,
            Err(e) => {
                let _ = self.agent.delete(&upload).call();
                return Err(e);
            }
        };
        let id = item["id"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or(FAILED)?;
        let path = format!("/me/drive/items/{}", quote(id));
        let grant = (|| -> Result<String> {
            if stopped() || item["size"] != size || !item["file"].is_object() {
                return Err(FAILED.into());
            }
            let link = url::Url::parse(&val(&item, "/webUrl"))?;
            if link.scheme() != "https"
                || !link.username().is_empty()
                || link.password().is_some()
                || link.query_pairs().any(|(k, _)| {
                    k.eq_ignore_ascii_case("authkey") || k.eq_ignore_ascii_case("access_token")
                })
                || !link.host_str().is_some_and(|h| {
                    h == "onedrive.live.com"
                        || h.ends_with(".sharepoint.com")
                        || h.ends_with(".sharepoint.us")
                })
            {
                return Err(FAILED.into());
            }
            let drive = self.req("GET", "/me/drive", &[("$select", "owner")], None)?;
            let owner = val(&drive, "/owner/user/id");
            if stopped() || owner.is_empty() {
                return Err(FAILED.into());
            }
            // A new item must have no other readers before the first grant.
            let permissions = format!("{path}/permissions");
            let private = self.req("GET", &permissions, &[], None)?;
            if !restricted(&private, &BTreeSet::new(), &owner)
                || stopped()
                || !authorize()
                || stopped()
            {
                return Err(FAILED.into());
            }
            tracing::info!(count = readers.len(), "Granting OneDrive read access");
            let recipients = readers
                .iter()
                .map(|email| json!({"email":email}))
                .collect::<Vec<_>>();
            let request = json!({
                "requireSignIn": true,
                "sendInvitation": false,
                "roles": ["read"],
                "recipients": recipients,
                "retainInheritedPermissions": false
            });
            let grants = self.req("POST", &format!("{path}/invite"), &[], Some(&request))?;
            if grants["value"]
                .as_array()
                .is_none_or(|a| a.is_empty() || a.iter().any(|p| !p["error"].is_null()))
            {
                return Err(FAILED.into());
            }
            let page = self.req("GET", &permissions, &[], None)?;
            if !restricted(&page, readers, &owner) {
                return Err(FAILED.into());
            }
            Ok(link.to_string())
        })();
        if grant.is_err() {
            let removed = self.req("DELETE", &path, &[], None).is_ok();
            tracing::warn!(removed, "OneDrive upload canceled or access not verified");
        }
        grant
    }
}
