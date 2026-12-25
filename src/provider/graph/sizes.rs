//! Message sizes and the names of attachments. Microsoft tells them for one
//! message at a time only, so they are asked for in batches.
use super::*;

/// Time spent waiting on a busy server; what is left over is asked for after
/// the next sync.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);
/// No other batch is asked for after this long, so that the sizes read so far
/// are told before the caller stops waiting.
/// Tests wait longer, as many of them share the computer.
const ENOUGH: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 20 } else { 8 });
/// The most messages asked about in one batch. The server answers for one
/// after another, and all of them within the time of one request.
pub(in crate::provider) const CHAIN: usize = 5;
/// How long a busy server is left alone when it does not say, in seconds.
const BUSY: u64 = 5 * 60;

/// What a server told about some messages.
#[derive(Default)]
struct Told {
    /// By remote ID; null for a message that is gone or refused.
    answers: serde_json::Map<String, Value>,
    /// Those the server failed on, or refused when it gave no other.
    failed: Vec<String>,
    /// The server is busy: seconds to leave it alone.
    busy: Option<u64>,
    /// A batch took too long. What was told before it is here.
    slow: bool,
    /// How many to ask about in one batch the next time.
    chain: usize,
}
impl Told {
    fn as_event(&self, field: &str) -> Value {
        json!({field:self.answers,"failed":self.failed,"busy":self.busy,"slow":self.slow,"chain":self.chain})
    }
}

impl Graph {
    /// The size of each message in bytes, as `sizes: {remote: size}`: null when
    /// the server has none to tell, and no entry when it could not answer.
    pub(in crate::provider) fn message_sizes(&self, remotes: &[String], chain: usize) -> Result<Value> {
        let url = |remote: &str| {
            format!("/me/messages/{remote}?$select=id&$expand=singleValueExtendedProperties($filter=id%20eq%20'Integer%200x0E08')")
        };
        let told = self.ask_each(remotes, chain, &url, &|body| size_of(body).map_or(Value::Null, |n| json!(n)))?;
        Ok(told.as_event("sizes"))
    }

    /// The names of each message's attachments, never what is in them, as
    /// `names: {remote: [...]}`: null when the message is gone or refused.
    /// `failed` has those the server failed on, for another time. Microsoft
    /// sends the list in one page; if it ever did not, the first one counts.
    pub(in crate::provider) fn file_names(&self, remotes: &[String], chain: usize) -> Result<Value> {
        let url = |remote: &str| format!("/me/messages/{remote}/attachments?$select=id,name,size,contentType,isInline");
        let read = |body: &Value| {
            let files = body["value"].as_array().into_iter().flatten();
            json!(files.map(|f| super::super::listed_file(&val(f, "/name"), &f["size"], f["isInline"] == true)).collect::<Vec<_>>())
        };
        Ok(self.ask_each(remotes, chain, &url, &read)?.as_event("names"))
    }

    /// Why nothing more is asked for now, when the server is busy.
    pub(in crate::provider) fn not_now(&self, e: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
        let said = *self.retry_after.lock().unwrap_or_else(|e| e.into_inner());
        let busy = e.downcast_ref::<Status>().is_some_and(|s| {
            s.0 == 429 || s.0 == 503 && said.is_some() || matches!(s.0, 400 | 403) && super::super::throttled(&s.1)
        });
        if !busy {
            return e;
        }
        Box::new(super::super::NotNow { why: e.to_string(), pause: said.unwrap_or(BUSY), challenge: false })
    }

    /// Asks one thing about each message, `chain` of them in one batch, and
    /// stops as soon as the server is busy, slow or fails.
    ///
    /// A mailbox answers four requests at once and no more, the person's own
    /// included, so those of a batch wait for each other. Microsoft leaves out
    /// what follows a message it has no answer for: that is asked again.
    fn ask_each(
        &self,
        remotes: &[String],
        chain: usize,
        url: &dyn Fn(&str) -> String,
        read: &dyn Fn(&Value) -> Value,
    ) -> Result<Told> {
        let chain = chain.clamp(1, CHAIN);
        let mut told = Told { chain, ..Default::default() };
        // A request that took this long was given up, or the next may be.
        let long = self.limit * 3 / 4;
        let mut slowest = std::time::Duration::ZERO;
        let mut waiting: Vec<&String> = remotes.iter().collect();
        let mut refused: Vec<&String> = vec![];
        let mut given = false;
        let mut patience = PATIENCE;
        let begun = std::time::Instant::now();
        while !waiting.is_empty() && begun.elapsed() < ENOUGH {
            let chunk: Vec<&String> = waiting.iter().take(chain).copied().collect();
            let requests: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(i, remote)| {
                    let mut request = json!({
                        "id": i.to_string(),
                        "method": "GET",
                        "url": url(&quote(remote)),
                        "headers": {"Prefer": "IdType=\"ImmutableId\""}
                    });
                    if i > 0 {
                        request["dependsOn"] = json!([(i - 1).to_string()]);
                    }
                    request
                })
                .collect();
            let body = json!({"requests": requests});
            let sent = std::time::Instant::now();
            let answer = match self.req_with_budget("POST", "/$batch", &[], Some(&body), Some(&mut patience)) {
                Ok(answer) => answer,
                // Fewer have time enough. One alone is too slow by itself.
                Err(e) if e.downcast_ref::<Status>().map_or(sent.elapsed() >= long, |s| s.0 == 504) => {
                    told.slow = true;
                    told.chain = (chunk.len() / 2).max(1);
                    if let [alone] = chunk.as_slice() {
                        told.failed.push(alone.to_string());
                    }
                    break;
                }
                // What was read before this is kept.
                Err(e) if !told.answers.is_empty() => {
                    told.busy = super::super::pause_of(self.not_now(e).as_ref()).or(told.busy);
                    break;
                }
                Err(e) => return Err(e),
            };
            slowest = slowest.max(sent.elapsed());
            // Those without any answer count as failed.
            let mut silent = chunk.clone();
            let mut settled: Vec<&String> = vec![];
            let mut failed = false;
            for reply in answer["responses"].as_array().into_iter().flatten() {
                let Some(remote) = reply["id"].as_str().and_then(|i| chunk.get(i.parse::<usize>().ok()?).copied()) else {
                    continue;
                };
                silent.retain(|r| *r != remote);
                let throttled = super::super::throttled(&val(&reply["body"], "/error/code"));
                let retry = batch_header(reply, "retry-after").as_deref().and_then(retry_after_secs);
                match reply["status"].as_u64().unwrap_or(0) {
                    200 => {
                        given = true;
                        told.answers.insert(remote.clone(), read(&reply["body"]));
                    }
                    404 | 410 => {
                        told.answers.insert(remote.clone(), Value::Null);
                    }
                    400 | 403 if !throttled => refused.push(remote),
                    // It waited for one that had no answer.
                    424 => continue,
                    // A busy server says nothing about the message.
                    status if status == 429 || throttled || status == 503 && retry.is_some() => {
                        told.busy = told.busy.max(Some(retry.unwrap_or(BUSY)));
                        continue;
                    }
                    _ => {
                        failed = true;
                        told.failed.push(remote.clone());
                    }
                }
                settled.push(remote);
            }
            told.failed.extend(silent.iter().map(|r| r.to_string()));
            waiting.retain(|r| !settled.contains(r));
            // Refused every time, it is the server's doing rather than the messages'.
            let refuses_all = !given && refused.len() > 1;
            if told.busy.is_some() || failed || !silent.is_empty() || settled.is_empty() || refuses_all {
                break;
            }
        }
        // One more in a batch, when there is time for it by far.
        if !told.slow && !slowest.is_zero() && slowest * (chain as u32 + 1) < long * chain as u32 {
            told.chain = (chain + 1).min(CHAIN);
        }
        for remote in refused {
            if given {
                told.answers.insert(remote.clone(), Value::Null);
            } else {
                told.failed.push(remote.clone());
            }
        }
        Ok(told)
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
    fn sizes_are_read_a_few_at_a_time() {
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
        let sizes = graph(&url).message_sizes(&remotes, CHAIN).unwrap()["sizes"].take();
        assert_eq!(sizes.as_object().unwrap().len(), 45);
        assert_eq!((&sizes["m44"], &sizes["m3"], &sizes["m4"]), (&json!(44_000), &Value::Null, &Value::Null));
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 9);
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
        let told = graph(&url).message_sizes(&remotes, CHAIN).unwrap();
        assert_eq!(told, json!({"sizes":{"m0":7},"failed":[],"busy":300,"slow":false,"chain":5}));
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
        let told = graph(&url).file_names(&remotes, CHAIN).unwrap();
        assert_eq!(told["names"]["m1"], json!([
            {"name":"Roof 1.pdf","size":900,"isInline":false},{"name":"logo.png","size":10,"isInline":true}]));
        // Gone: nothing more to ask. The one that failed and the one without
        // an answer are told apart from a busy server, and all three stop it.
        assert!(told["names"].as_object().unwrap().contains_key("m3") && told["names"]["m3"].is_null());
        assert_eq!((&told["failed"], &told["busy"]), (&json!(["m22", "m24"]), &json!(300)));
        assert_eq!(told["names"].as_object().unwrap().len(), 22);
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 5);
        let first: Value = serde_json::from_str(&log[0].body).unwrap();
        for q in first["requests"].as_array().unwrap() {
            assert!(val(q, "/url").ends_with("/attachments?$select=id,name,size,contentType,isInline"), "{q}");
        }
    }

    /// Answers a batch as Microsoft does: what waits for a request without an
    /// answer is not done.
    fn in_turn(r: &crate::provider::fixtures::Request, one: impl Fn(u64) -> Value) -> (u16, String) {
        let body: Value = serde_json::from_str(&r.body).unwrap();
        let mut stopped = false;
        let mut answers = vec![];
        for (i, q) in body["requests"].as_array().unwrap().iter().enumerate() {
            let before = if i == 0 { Value::Null } else { json!([(i - 1).to_string()]) };
            assert_eq!(q["dependsOn"], before, "never two at once");
            let n = val(q, "/url").trim_start_matches("/me/messages/m").split('/').next().unwrap().parse().unwrap();
            let mut answer = if stopped { json!({"status":424}) } else { one(n) };
            stopped |= answer["status"] != 200;
            answer["id"] = q["id"].clone();
            answers.push(answer);
        }
        (200, json!({"responses":answers}).to_string())
    }

    #[test]
    fn a_batch_goes_on_after_a_message_without_an_answer() {
        let (url, log) = crate::provider::fixtures::http(|r| {
            in_turn(r, |n| match n {
                3 => json!({"status":404,"body":{"error":{"code":"ErrorItemNotFound"}}}),
                9 => json!({"status":403,"body":{"error":{"code":"ErrorAccessDenied"}}}),
                30 => json!({"status":429,"headers":{"Retry-After":"900"},"body":{"error":{"code":"TooManyRequests"}}}),
                _ => json!({"status":200,"body":{"value":[]}}),
            })
        });
        let remotes: Vec<String> = (0..60).map(|n| format!("m{n}")).collect();
        let told = graph(&url).file_names(&remotes, CHAIN).unwrap();
        assert_eq!(told["names"].as_object().unwrap().len(), 30);
        assert!(told["names"]["m3"].is_null() && told["names"]["m9"].is_null() && told["names"]["m29"].is_array());
        // As long as the server says inside the batch.
        assert_eq!((&told["failed"], &told["busy"]), (&json!([]), &json!(900)));
        assert_eq!(log.lock().unwrap().len(), 8);
    }

    #[test]
    fn a_server_that_refuses_everything_does_not_say_that_there_are_no_names() {
        let (url, log) = crate::provider::fixtures::http(|r| {
            in_turn(r, |_| json!({"status":403,"body":{"error":{"code":"ErrorAccessDenied"}}}))
        });
        let remotes: Vec<String> = (0..60).map(|n| format!("m{n}")).collect();
        let told = graph(&url).file_names(&remotes, CHAIN).unwrap();
        assert_eq!(told, json!({"names":{},"failed":["m0","m1"],"busy":null,"slow":false,"chain":5}));
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_server_that_needs_a_second_for_each_message_still_tells_them_all() {
        // The seconds are only added up, so a busy computer changes nothing:
        // what fits in the time of a request is answered at once, and the rest
        // long after the request was given up.
        const LIMIT: u64 = 4;
        let (url, log) = crate::provider::fixtures::http(|r| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let asked = body["requests"].as_array().unwrap().iter();
            // One is slower than any request may be.
            let seconds: u64 = asked.map(|q| if val(q, "/url").contains("/m9/") { 99 } else { 1 }).sum();
            if seconds > LIMIT {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
            in_turn(r, |_| json!({"status":200,"body":{"value":[]}}))
        });
        let env = Env { graph: format!("{url}/v1.0"), authority: url.clone(), https_only: false, browser: |_| Ok(()) };
        // Twice that for the real request, all of it for the computer.
        let graph = Graph::with_timeout("tok", &env, 2 * LIMIT);
        let some = |from: usize, to: usize| (from..to).map(|n| format!("m{n}")).collect::<Vec<_>>();
        let told = graph.file_names(&some(0, 5), CHAIN).unwrap();
        assert_eq!(told, json!({"names":{},"failed":[],"busy":null,"slow":true,"chain":2}));
        let told = graph.file_names(&some(0, 4), 2).unwrap();
        assert_eq!((told["names"].as_object().unwrap().len(), &told["slow"]), (4, &json!(false)));
        // What was told before the slow one is kept, and it alone has failed.
        let told = graph.file_names(&some(8, 10), 1).unwrap();
        assert!(told["names"]["m8"].is_array());
        assert_eq!((&told["failed"], &told["slow"], &told["chain"]), (&json!(["m9"]), &json!(true), &json!(1)));
        assert_eq!(log.lock().unwrap().len(), 5);
    }
}
