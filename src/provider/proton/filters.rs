//! API contract: https://github.com/ProtonMail/WebClients/blob/main/packages/shared/lib/api/filters.ts
use super::*;
use crate::provider::server::{Changed, PreWriteError, ServerRules};
const FILTERS: &str = "/mail/v4/filters";
fn path(id: &str) -> String {
    format!("{FILTERS}/{}", quote(id))
}

impl ServerRules for Client {
    fn capabilities(&self) -> Value {
        // https://proton.me/support/sieve-advanced-custom-filters
        // "List of supported actions and tests". Proton supports return only
        // from include, and restricts vacation options and eligibility.
        let mut extensions=String::from("date envelope fileinto imap4flags reject variables relational regex comparator-i;ascii-numeric extlists vnd.proton.eval include vnd.proton.expire");
        if self.paid_mail {
            extensions.push_str(" vacation");
        }
        json!({"reorder":true,"proton":true,"sieve":extensions})
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        let response = Client::get(self, FILTERS)?;
        let mut rules = list(&response, "Filters")?.to_vec();
        for r in &mut rules {
            if !r["Sieve"].is_string() {
                let detail = Client::get(self, &path(&required(r, "/ID")?))?;
                if let Some(source) = detail["Filter"]["Sieve"].as_str() {
                    r["Sieve"] = json!(source)
                }
            }
        }
        rules.sort_by_key(|r| r["Priority"].as_u64());
        Ok(rules)
    }
    fn check(&mut self, script: &str) -> Result<()> {
        self.request(
            "PUT",
            "/mail/v4/filters/check",
            json!({"Sieve":script,"Version":2}),
        )?;
        Ok(())
    }
    fn create(&mut self, r: &Value) -> Result<Option<String>> {
        let script = required(r, "/Sieve").map_err(PreWriteError)?;
        self.check(&script).map_err(PreWriteError)?;
        let name = required(r, "/Name").map_err(PreWriteError)?;
        let res = self.request(
            "POST",
            FILTERS,
            json!({"Name":name,"Sieve":script,"Version":2,"Status":1}),
        )?;
        let id = res["Filter"]["ID"]
            .as_str()
            .or_else(|| res["ID"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(id)
    }
    fn update(&mut self, r: &Value, patch: &Value) -> Result<()> {
        let mut data = json!({});
        for k in ["Name", "Sieve", "Version", "Status"] {
            if let Some(v) = patch.get(k).or_else(|| r.get(k)) {
                data[k] = v.clone()
            }
        }
        if data["Sieve"] == r["Sieve"] {
            for k in ["Simple", "Tree"] {
                if let Some(v) = r.get(k) {
                    data[k] = v.clone()
                }
            }
        } else {
            data["Version"] = json!(2);
            let script = required(&data, "/Sieve").map_err(PreWriteError)?;
            self.check(&script).map_err(PreWriteError)?;
        }
        let id = required(r, "/ID").map_err(PreWriteError)?;
        self.request("PUT", &path(&id), data)?;
        Ok(())
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        self.request("DELETE", &path(id), Value::Null)?;
        Ok(())
    }
    fn reorder(&mut self, id: &str, position: u64) -> Result<()> {
        let mut ids = self
            .list()
            .map_err(PreWriteError)?
            .iter()
            .map(|r| required(r, "/ID").map_err(|e| PreWriteError(e).into()))
            .collect::<Result<Vec<_>>>()?;
        let old = ids.iter().position(|x| x == id).ok_or(Changed)?;
        let new = usize::try_from(position - 1)?;
        if new >= ids.len() {
            return Err(Changed.into());
        }
        let item = ids.remove(old);
        ids.insert(new, item);
        self.request("PUT", "/mail/v4/filters/order", json!({"FilterIDs":ids}))?;
        Ok(())
    }
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()> {
        self.request(
            "PUT",
            &format!("{}/{}", path(id), if on { "enable" } else { "disable" }),
            Value::Null,
        )?;
        Ok(())
    }
}
