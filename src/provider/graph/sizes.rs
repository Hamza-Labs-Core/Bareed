//! Message sizes and the names of attachments. Microsoft tells them for one
//! message at a time only, so they are asked for in batches.
use super::*;

/// Time spent waiting on a busy server; what is left over is asked for after
/// the next sync.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
/// No other batch is asked for after this long, so that the sizes read so far
/// are told before the caller stops waiting.
const ENOUGH: std::time::Duration = std::time::Duration::from_secs(8);

impl Graph {
    /// The size of each message in bytes, as `{remote: size}`: null when the
    /// server has none to tell, and no entry when it could not answer.
    pub(in crate::provider) fn message_sizes(&self, remotes: &[String]) -> Result<Value> {
        let url = |remote: &str| {
            format!("/me/messages/{remote}?$select=id&$expand=singleValueExtendedProperties($filter=id%20eq%20'Integer%200x0E08')")
        };
        Ok(Value::Object(self.ask_each(remotes, &url, &|body| size_of(body).map_or(Value::Null, |n| json!(n)))?.0))
    }

    /// The names of each message's attachments, never what is in them, as
    /// `names: {remote: [...]}`: null when the message is gone or refused.
    /// `failed` has those the server failed on, for another time. Microsoft
    /// sends the list in one page; if it ever did not, the first one counts.
    pub(in crate::provider) fn file_names(&self, remotes: &[String]) -> Result<Value> {
        let url = |remote: &str| format!("/me/messages/{remote}/attachments?$select=id,name,size,contentType,isInline");
        let read = |body: &Value| {
            let files = body["value"].as_array().into_iter().flatten();
            json!(files.map(|f| super::super::listed_file(&val(f, "/name"), &f["size"], f["isInline"] == true)).collect::<Vec<_>>())
        };
        let (names, failed) = self.ask_each(remotes, &url, &read)?;
        Ok(json!({"names":names,"failed":failed}))
    }

    /// Asks one thing about each message, and stops as soon as the server is
    /// busy or fails. Returns the answers by remote ID, null for a message
    /// that is gone or refused, and the messages the server failed on.
    fn ask_each(
        &self,
        remotes: &[String],
        url: &dyn Fn(&str) -> String,
        read: &dyn Fn(&Value) -> Value,
    ) -> Result<(serde_json::Map<String, Value>, Vec<String>)> {
        let mut out = serde_json::Map::new();
        let mut failed = vec![];
        let mut patience = PATIENCE;
        let begun = std::time::Instant::now();
        for chunk in remotes.chunks(BATCH_LIMIT) {
            if begun.elapsed() >= ENOUGH {
                break;
            }
            let requests: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(i, remote)| {
                    json!({
                        "id": i.to_string(),
                        "method": "GET",
                        "url": url(&quote(remote)),
                        "headers": {"Prefer": "IdType=\"ImmutableId\""}
                    })
                })
                .collect();
            let body = json!({"requests": requests});
            let answer = match self.req_with_budget("POST", "/$batch", &[], Some(&body), Some(&mut patience)) {
                Ok(answer) => answer,
                // What was read before this is kept.
                Err(_) if !out.is_empty() => break,
                Err(e) => return Err(e),
            };
            let mut left: Vec<&String> = chunk.iter().collect();
            let mut busy = false;
            for reply in answer["responses"].as_array().into_iter().flatten() {
                let Some(remote) = reply["id"].as_str().and_then(|i| chunk.get(i.parse::<usize>().ok()?)) else { continue };
                let throttled = super::super::throttled(&val(&reply["body"], "/error/code"));
                match reply["status"].as_u64().unwrap_or(0) {
                    200 => {
                        out.insert(remote.clone(), read(&reply["body"]));
                    }
                    400 | 403 | 404 | 410 if !throttled => {
                        out.insert(remote.clone(), Value::Null);
                    }
                    status => {
                        busy = true;
                        // Only a busy server says nothing about the message.
                        if status != 429 && !throttled {
                            continue;
                        }
                    }
                }
                left.retain(|r| *r != remote);
            }
            // Those without any answer count as well.
            failed.extend(left.iter().map(|r| r.to_string()));
            if busy || !left.is_empty() {
                break;
            }
        }
        Ok((out, failed))
    }
}

fn size_of(msg: &Value) -> Option<u64> {
    let found = msg["singleValueExtendedProperties"].as_array()?.iter().find(|p| {
        let id = val(p, "/id").to_ascii_lowercase();
        matches!(id.trim(), "integer 0x0e08" | "integer 0xe08")
    })?;
    found["value"].as_u64().or_else(|| found["value"].as_str()?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(url: &str) -> Graph {
        let env = Env { graph: format!("{url}/v1.0"), authority: url.to_owned(), https_only: false, browser: |_| Ok(()) };
        Graph::new("tok", &env)
    }

    #[test]
    fn sizes_are_read_twenty_at_a_time() {
        let (url, log) = crate::provider::fixtures::http(|r| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answers: Vec<Value> = body["requests"].as_array().unwrap().iter().map(|q| {
                let url = val(q, "/url");
                let n: u64 = url.trim_start_matches("/me/messages/m").split('?').next().unwrap().parse().unwrap();
                match n {
                    3 => json!({"id":q["id"],"status":404,"body":{"error":{"code":"ErrorItemNotFound"}}}),
                    4 => json!({"id":q["id"],"status":200,"body":{"id":"m4"}}),
                    _ => json!({"id":q["id"],"status":200,"body":{"id":format!("m{n}"),
                        "singleValueExtendedProperties":[{"id":"Integer 0xe08","value":(n * 1000).to_string()}]}}),
                }
            }).collect();
            (200, json!({"responses":answers}).to_string())
        });
        let remotes: Vec<String> = (0..45).map(|n| format!("m{n}")).collect();
        let sizes = graph(&url).message_sizes(&remotes).unwrap();
        assert_eq!(sizes.as_object().unwrap().len(), 45);
        assert_eq!((&sizes["m44"], &sizes["m3"], &sizes["m4"]), (&json!(44_000), &Value::Null, &Value::Null));
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 3);
        let first: Value = serde_json::from_str(&log[0].body).unwrap();
        assert_eq!(first["requests"][0]["headers"]["Prefer"], "IdType=\"ImmutableId\"");
        assert_eq!(first["requests"][0]["method"], "GET");
    }

    #[test]
    fn a_busy_server_leaves_the_rest_for_later() {
        let (url, log) = crate::provider::fixtures::http(|r| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answers: Vec<Value> = body["requests"].as_array().unwrap().iter().enumerate().map(|(i, q)| {
                if i == 0 {
                    json!({"id":q["id"],"status":200,"body":{"singleValueExtendedProperties":[{"id":"Integer 0x0E08","value":"7"}]}})
                } else {
                    json!({"id":q["id"],"status":429,"body":{"error":{"code":"TooManyRequests"}}})
                }
            }).collect();
            (200, json!({"responses":answers}).to_string())
        });
        let remotes: Vec<String> = (0..45).map(|n| format!("m{n}")).collect();
        assert_eq!(graph(&url).message_sizes(&remotes).unwrap(), json!({"m0":7}));
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn names_of_files_are_read_without_what_is_in_them() {
        let (url, log) = crate::provider::fixtures::http(|r| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let answers: Vec<Value> = body["requests"].as_array().unwrap().iter().filter_map(|q| {
                let url = val(q, "/url");
                let n: u64 = url.trim_start_matches("/me/messages/m").split('/').next().unwrap().parse().unwrap();
                let (status, body) = match n {
                    3 => (404, json!({"error":{"code":"ErrorItemNotFound"}})),
                    22 => (500, json!({"error":{"code":"ErrorInternalServerError"}})),
                    23 => (429, json!({"error":{"code":"TooManyRequests"}})),
                    24 => return None,
                    _ => (200, json!({"value":[
                        {"id":"f","name":format!("Roof\u{202e} {n}\n.pdf"),"size":900,"contentType":"application/pdf","isInline":false},
                        {"id":"g","name":"logo.png","size":10,"contentType":"image/png","isInline":true}]})),
                };
                Some(json!({"id":q["id"],"status":status,"body":body}))
            }).collect();
            (200, json!({"responses":answers}).to_string())
        });
        let remotes: Vec<String> = (0..60).map(|n| format!("m{n}")).collect();
        let told = graph(&url).file_names(&remotes).unwrap();
        assert_eq!(told["names"]["m1"], json!([
            {"name":"Roof 1.pdf","size":900,"isInline":false},{"name":"logo.png","size":10,"isInline":true}]));
        // Gone: nothing more to ask. The one that failed and the one without
        // an answer are told apart from a busy server, and all three stop it.
        assert!(told["names"].as_object().unwrap().contains_key("m3") && told["names"]["m3"].is_null());
        assert_eq!(told["failed"], json!(["m22", "m24"]));
        assert_eq!(told["names"].as_object().unwrap().len(), 37);
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        let first: Value = serde_json::from_str(&log[0].body).unwrap();
        for q in first["requests"].as_array().unwrap() {
            assert!(val(q, "/url").ends_with("/attachments?$select=id,name,size,contentType,isInline"), "{q}");
        }
    }
}
