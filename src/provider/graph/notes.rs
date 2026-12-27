//! Microsoft Graph OneNote pages. Revisions only ever create new pages.
use super::*;
impl Graph {
    pub(crate) fn note(&self, request: &Value) -> Result<Value> {
        let error = crate::i18n::tr("OneNote is unavailable. Your notes are saved locally.");
        let auth = format!("Bearer {}", self.token);
        if request["action"] == "create" {
            let text = crate::print::escape_html(&val(request, "/text")).replace('\n', "<br/>");
            let html = format!(
                "<html><head><title>Bareed</title></head><body><p>{text}</p></body></html>"
            );
            let mut response = self
                .agent
                .post(self.url("/me/onenote/pages?sectionName=Bareed")?.as_str())
                .header("Authorization", &auth)
                .content_type("text/html; charset=utf-8")
                .send(html.as_bytes())
                .map_err(|_| error)?;
            if !response.status().is_success() {
                return Err(error.into());
            }
            let page: Value = serde_json::from_slice(
                &response
                    .body_mut()
                    .with_config()
                    .limit(1024 * 1024)
                    .read_to_vec()?,
            )?;
            return Ok(json!({"id":page["id"],"revision":page["lastModifiedDateTime"]}));
        }
        let id = quote(&val(request, "/id"));
        let path = format!("/me/onenote/pages/{id}");
        let page = self
            .req(
                "GET",
                &path,
                &[("$select", "id,lastModifiedDateTime")],
                None,
            )
            .map_err(|_| error)?;
        let mut result = json!({"id":page["id"],"revision":page["lastModifiedDateTime"]});
        if !result["revision"].is_string() {
            return Err(error.into());
        }
        if result["revision"] != request["revision"] {
            let mut response = self
                .agent
                .get(self.url(&format!("{path}/content"))?.as_str())
                .header("Authorization", &auth)
                .call()
                .map_err(|_| error)?;
            if !response.status().is_success() {
                return Err(error.into());
            }
            let html = response
                .body_mut()
                .with_config()
                .limit(2 * 1024 * 1024)
                .read_to_string()?;
            result["text"] = json!(crate::rich::plain(&html));
        }
        Ok(result)
    }
}
