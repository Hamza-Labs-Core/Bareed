//! Message sizes. Microsoft tells them for one message at a time only, so
//! they are asked for in batches.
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
        let mut out = serde_json::Map::new();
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
                        "url": format!(
                            "/me/messages/{}?$select=id&$expand=singleValueExtendedProperties($filter=id%20eq%20'Integer%200x0E08')",
                            quote(remote)
                        ),
                        "headers": {"Prefer": "IdType=\"ImmutableId\""}
                    })
                })
                .collect();
            let body = json!({"requests": requests});
            let answer = match self.req_with_budget("POST", "/$batch", &[], Some(&body), Some(&mut patience)) {
                Ok(answer) => answer,
                // The sizes read before this are kept.
                Err(_) if !out.is_empty() => break,
                Err(e) => return Err(e),
            };
            let mut busy = false;
            for reply in answer["responses"].as_array().into_iter().flatten() {
                let Some(remote) = reply["id"].as_str().and_then(|i| chunk.get(i.parse::<usize>().ok()?)) else { continue };
                match reply["status"].as_u64().unwrap_or(0) {
                    200 => {
                        out.insert(remote.clone(), size_of(&reply["body"]).map_or(Value::Null, |n| json!(n)));
                    }
                    400 | 403 | 404 | 410 if !super::super::throttled(&val(&reply["body"], "/error/code")) => {
                        out.insert(remote.clone(), Value::Null);
                    }
                    _ => busy = true,
                }
            }
            if busy {
                break;
            }
        }
        Ok(Value::Object(out))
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
}
