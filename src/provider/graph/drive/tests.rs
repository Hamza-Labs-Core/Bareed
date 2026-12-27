use super::*;
use crate::provider::{fixtures, google};

fn permission(address: &str) -> Value {
    json!({"roles":["read"],"grantedToV2":{"user":{"email":address}}})
}

#[test]
fn only_named_readers_can_open_the_item() {
    let readers = BTreeSet::from(["one@example.test".to_owned(), "two@example.test".to_owned()]);
    let owner = json!({"roles":["owner"],"grantedTo":{"user":{"id":"owner"}}});
    let mut list =
        json!({"value":[owner,permission("one@example.test"),permission("TWO@example.test")]});
    assert!(restricted(&list, &readers, "owner"));
    for bad in [
        json!({"roles":["read"],"link":{"scope":"anonymous"}}),
        json!({"roles":["read"],"link":{"scope":"organization"}}),
        json!({"roles":["write"],"grantedTo":{"user":{"email":"two@example.test"}}}),
        json!({"roles":["read"],"grantedToV2":{
            "user":{"email":"two@example.test"}, "siteUser":{"email":"someone@example.test"}
        }}),
        permission("other@example.test"),
        permission("one@example.test"),
    ] {
        list["value"][2] = bad;
        assert!(!restricted(&list, &readers, "owner"));
    }
    list["value"][2] = permission("two@example.test");
    list["@odata.nextLink"] = json!("more");
    assert!(!restricted(&list, &readers, "owner"));
    assert_eq!(
        google::DEFAULT_SCOPES,
        "https://mail.google.com/ openid email"
    );
    assert!(!google::GMAIL_FILTERS_SCOPES.contains("drive"));
}

#[test]
fn only_files_above_the_limit_enter_review() {
    use crate::attachments::{Oversize, SEND_LIMIT};
    let f = tempfile::NamedTempFile::new().unwrap();
    f.as_file().set_len(SEND_LIMIT).unwrap();
    assert!(Oversize::open(f.path()).is_none());
    f.as_file().set_len(SEND_LIMIT + 1).unwrap();
    let reviewed = Oversize::open(f.path()).unwrap();
    assert_eq!(reviewed.size, SEND_LIMIT + 1);
}

#[test]
fn cancel_before_or_during_upload_never_grants_access() {
    for during in [false, true] {
        let state = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!during));
        let stopped = state.clone();
        let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
        let address = base.clone();
        let (url, log) = fixtures::http(move |req| {
            if req.path.ends_with("createUploadSession") {
                return (
                    200,
                    json!({"uploadUrl":format!("{}/upload",address.get().unwrap())}).to_string(),
                );
            }
            if req.method == "PUT" {
                stopped.store(true, Ordering::Release);
                return (
                    202,
                    json!({"nextExpectedRanges":[format!("{}-",UPLOAD_CHUNK)]}).to_string(),
                );
            }
            (204, String::new())
        });
        base.set(url.clone()).unwrap();
        let graph = Graph::new(
            &uuid::Uuid::new_v4().to_string(),
            &Env {
                graph: url,
                https_only: false,
                ..Default::default()
            },
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        let size = crate::attachments::SEND_LIMIT + 1;
        file.as_file().set_len(size).unwrap();
        let readers = BTreeSet::from(["one@example.test".to_owned()]);
        let result = graph.upload_link(
            file.reopen().unwrap(),
            size,
            "file.txt",
            &readers,
            &state,
            || panic!("No grant after cancellation"),
        );
        assert!(result.is_err());
        let log = log.lock().unwrap();
        assert!(
            !log.iter()
                .any(|r| r.path.ends_with("invite") || r.path.ends_with("createLink"))
        );
        if during {
            assert!(log.iter().any(|r| r.method == "DELETE"));
            assert!(
                log.iter()
                    .any(|r| r.method == "PUT"
                        && !r.headers.to_lowercase().contains("authorization:"))
            );
        } else {
            assert!(log.is_empty());
        }
    }
}

#[test]
fn upload_grants_only_the_reviewed_addresses_and_checks_permissions_before_returning() {
    use std::sync::{Arc, OnceLock, atomic::AtomicU64};
    let base = Arc::new(OnceLock::<String>::new());
    let address = base.clone();
    let size = crate::attachments::SEND_LIMIT + 1;
    let received = AtomicU64::new(0);
    let shared = AtomicBool::new(false);
    let (url, log) = fixtures::http(move |req| {
        if req.path.ends_with("createUploadSession") {
            return (
                200,
                json!({"uploadUrl":format!("{}/upload",address.get().unwrap())}).to_string(),
            );
        }
        if req.method == "PUT" {
            let n = req.body.len() as u64;
            let total = received.fetch_add(n, Ordering::Relaxed) + n;
            if total == size {
                return (201,json!({"id":"item","file":{},"size":size,"webUrl":"https://onedrive.live.com/file"}).to_string());
            }
            return (
                202,
                json!({"nextExpectedRanges":[format!("{total}-")]}).to_string(),
            );
        }
        if req.path.starts_with("/me/drive?") {
            return (200, json!({"owner":{"user":{"id":"owner"}}}).to_string());
        }
        if req.path.ends_with("/permissions") && !shared.load(Ordering::Acquire) {
            return (
                200,
                json!({"value":[{"roles":["owner"],"grantedTo":{"user":{"id":"owner"}}}]})
                    .to_string(),
            );
        }
        if req.path.ends_with("/invite") {
            shared.store(true, Ordering::Release);
        }
        if req.path.ends_with("/invite") || req.path.ends_with("/permissions") {
            return (
                200,
                json!({"value":[permission("reader@example.test")]}).to_string(),
            );
        }
        (400, String::new())
    });
    base.set(url.clone()).unwrap();
    let graph = Graph::new(
        &uuid::Uuid::new_v4().to_string(),
        &Env {
            graph: url,
            https_only: false,
            ..Default::default()
        },
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(size).unwrap();
    let readers = BTreeSet::from(["reader@example.test".to_owned()]);
    let link = graph
        .upload_link(
            file.reopen().unwrap(),
            size,
            "report.bin",
            &readers,
            &AtomicBool::new(false),
            || true,
        )
        .unwrap();
    assert_eq!(link, "https://onedrive.live.com/file");
    let log = log.lock().unwrap();
    let request = log.iter().find(|r| r.path.ends_with("/invite")).unwrap();
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["roles"], json!(["read"]));
    assert_eq!(body["sendInvitation"], false);
    assert_eq!(body["requireSignIn"], true);
    assert_eq!(body["recipients"], json!([{"email":"reader@example.test"}]));
    assert!(log.last().unwrap().path.ends_with("/permissions"));
    assert_eq!(
        log.iter()
            .filter(|r| r.path.ends_with("/permissions"))
            .count(),
        2
    );
    let mut draft =
        json!({"to":"reader@example.test","body":link,"oneDriveLinks":{(link):readers}});
    let config = json!({"provider":"outlook"});
    crate::provider::delivery::validate(&config, &draft).unwrap();
    draft["cc"] = json!("other@example.test");
    assert!(crate::provider::delivery::validate(&config, &draft).is_err());
}
