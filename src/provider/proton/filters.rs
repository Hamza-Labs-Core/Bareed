use super::*;
use crate::provider::server::ServerRules;
const FILTERS: &str = "/mail/v4/filters";
fn path(id: &str) -> String {
    format!("{FILTERS}/{}", quote(id))
}
impl ServerRules for Client {
    fn capabilities(&self) -> Value {
        json!({"reorder":true,"sieve":"fileinto imap4flags variables vacation body envelope date relational comparator-i;ascii-numeric copy mailbox regex include spamtest virustest editheader duplicate enotify reject ereject"})
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        let response = Client::get(self, FILTERS)?;
        let mut rules = list(&response, "Filters")?.to_vec();
        rules.sort_by_key(|r| r["Priority"].as_u64());
        Ok(rules)
    }
    fn create(&mut self, r: &Value) -> Result<()> {
        self.request("POST",FILTERS,json!({"Name":required(r,"/Name")?,"Script":required(r,"/Script")?,"Version":2,"Status":1}))?;
        Ok(())
    }
    fn update(&mut self, r: &Value, patch: &Value) -> Result<()> {
        let mut data = json!({});
        for k in ["Name", "Script", "Version", "Status", "Priority"] {
            if let Some(v) = patch.get(k).or_else(|| r.get(k)) {
                data[k] = v.clone()
            }
        }
        self.request("PUT", &path(&required(r, "/ID")?), data)?;
        Ok(())
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        self.request("DELETE", &path(id), Value::Null)?;
        Ok(())
    }
    fn reorder(&mut self, id: &str, position: u64) -> Result<()> {
        self.request(
            "PUT",
            &format!("{}/order", path(id)),
            json!({"Priority":position}),
        )?;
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
