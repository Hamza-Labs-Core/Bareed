//! Contacts keep every field through files and CardDAV. The fixtures are
//! stored People records, the shape the rest of the app reads.
use super::*;
use crate::{
    jobs,
    provider::fixtures::{http_with_headers, Request},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

fn nadia() -> Value {
    json!({
        "displayName": "نادية الهاشمي",
        "emailAddresses": [
            {"address":"nadia@example.test"},
            {"address":"nadia.work@example.test"},
            {"address":"n.hashimi@example.test"},
            {"address":"fourth@example.test"}
        ],
        "companyName": "شركة الواحة; فرع الرياض",
        "department": "الهندسة",
        "jobTitle": "Lead, Platform \"Core\"",
        "mobilePhone": "+966 50 000 0001",
        "businessPhones": ["+966 11 000 0002", "+966 11 000 0003", "+966 11 000 0004"],
        "homePhones": ["+966 11 000 0005"],
        "morePhones": [
            {"type":"mobile","number":"+966 50 000 0006"},
            {"type":"workFax","number":"+966 11 000 0007"},
            {"type":"pager","number":"555-0100"}
        ],
        "homeAddress": {"street":"١٢ شارع العليا\nشقة ٤","city":"الرياض","state":"الرياض","postalCode":"12211","countryOrRegion":"السعودية"},
        "businessAddress": {"street":"1 Main St, Floor 2; East","city":"London","postalCode":"N1 7AA","countryOrRegion":"United Kingdom"},
        "otherAddress": {"street":"PO Box 9","city":"Jeddah"},
        "birthday": "1990-05-17T00:00:00Z",
        "businessHomePage": "https://example.test/nadia",
        "categories": ["Clients", "عملاء"],
        "personalNotes": "First line, with \\ and ; marks\nالسطر الثاني"
    })
}
fn plain() -> Value {
    json!({"displayName":"Anne","emailAddresses":[{"address":"anne@example.test"}],"companyName":"Paris"})
}
fn parse(text: &str, vcf: bool) -> Vec<Contact> {
    if vcf {
        cards(text).unwrap()
    } else {
        csv(text.trim_start_matches('\u{feff}')).unwrap()
    }
}
fn items(rows: &[Contact]) -> Vec<Value> {
    rows.iter().map(Contact::item).collect()
}

#[test]
fn every_field_survives_both_file_formats_in_arabic_and_english() {
    let sample = vec![nadia(), plain()];
    let rows: Vec<Contact> = sample.iter().map(Contact::from_item).collect();
    assert_eq!(items(&rows), sample, "the record itself reads back");
    for vcf in [true, false] {
        let text = export(&rows, vcf);
        assert_eq!(items(&parse(&text, vcf)), sample, "vcf: {vcf}\n{text}");
        if vcf {
            assert!(text.split("\r\n").all(|line| line.len() <= 75));
        }
    }
}

#[test]
fn a_contact_without_email_can_be_exported_and_imported_again() {
    let phone_only = json!({"displayName":"Reception","emailAddresses":[],"companyName":"","mobilePhone":"+44 20 7946 0000"});
    let rows = vec![Contact::from_item(&phone_only)];
    for vcf in [true, false] {
        let read = parse(&export(&rows, vcf), vcf);
        let (new, dupes) = preview([read.clone(), read].concat(), &[]).unwrap();
        assert_eq!(items(&new), std::slice::from_ref(&phone_only));
        assert_eq!(dupes.len(), 1);
    }
    let nameless = json!({"emailAddresses":[{"address":"a@example.test"}]});
    assert!(preview(vec![Contact::from_item(&nameless)], &[]).is_err());
}

#[test]
fn version_four_cards_with_typed_uris_and_groups_are_read() {
    let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Omar\r\n\
        item1.EMAIL;TYPE=work;PREF=1:omar@example.test\r\nEMAIL;TYPE=home:omar.home@example.test\r\n\
        TEL;VALUE=uri;TYPE=\"voice,cell\":tel:+1-555-0100\r\nTEL;TYPE=home:+1-555-0101\r\n\
        TEL;WORK;FAX:+1-555-0102\r\n\
        ADR;TYPE=work;LABEL=\"1 High St: Office; B\":;Suite 5;1 High St;London;;N1;UK\r\n\
        ORG:Example;Research;Lab\r\nTITLE:Engineer\r\nBDAY:19850402\r\n\
        NOTE:One\\nTwo\r\nEND:VCARD\r\n";
    assert_eq!(
        cards(card).unwrap()[0].item(),
        json!({
            "displayName":"Omar",
            "emailAddresses":[{"address":"omar@example.test"},{"address":"omar.home@example.test"}],
            "companyName":"Example","department":"Research; Lab","jobTitle":"Engineer",
            "mobilePhone":"+1-555-0100","homePhones":["+1-555-0101"],
            "morePhones":[{"type":"workFax","number":"+1-555-0102"}],
            "businessAddress":{"street":"Suite 5\n1 High St","city":"London","postalCode":"N1","countryOrRegion":"UK"},
            "birthday":"1985-04-02T00:00:00Z","personalNotes":"One\nTwo"
        })
    );
}

#[test]
fn an_outlook_csv_export_is_read() {
    let text = "First Name,Middle Name,Last Name,Company,Department,Job Title,Business Street,Business Street 2,Business City,Business Country/Region,Business Phone,Business Phone 2,Mobile Phone,Home Fax,Birthday,Categories,E-mail Address,E-mail 2 Address,Notes,Web Page\r\n\
        ندى,,علي,Contoso,المبيعات,Manager,1 Main St,Floor 2,Cairo,Egypt,111,222,333,444,5/17/1990,Blue;Red,nada@example.test,nada2@example.test,\"One\r\nTwo\",https://example.test\r\n\
        Sam,,Lee,,,,,,,,,,,,0/0/00,,sam@example.test,,,\r\n";
    let rows = csv(text).unwrap();
    assert_eq!(
        rows[0].item(),
        json!({
            "displayName":"ندى علي",
            "emailAddresses":[{"address":"nada@example.test"},{"address":"nada2@example.test"}],
            "companyName":"Contoso","department":"المبيعات","jobTitle":"Manager",
            "mobilePhone":"333","businessPhones":["111","222"],
            "morePhones":[{"type":"homeFax","number":"444"}],
            "businessAddress":{"street":"1 Main St\nFloor 2","city":"Cairo","countryOrRegion":"Egypt"},
            "birthday":"1990-05-17T00:00:00Z","businessHomePage":"https://example.test",
            "categories":["Blue","Red"],"personalNotes":"One\r\nTwo"
        })
    );
    assert_eq!(
        rows[1].item(),
        json!({"displayName":"Sam Lee","emailAddresses":[{"address":"sam@example.test"}],"companyName":""})
    );
}

/// An address book that enforces versions, as a CardDAV server does.
#[derive(Default)]
struct Book {
    cards: BTreeMap<String, (u32, String)>,
    /// A property the server silently leaves out of what it stores.
    drops: Option<&'static str>,
    /// Another device changes this card right after the next write.
    touched: Option<&'static str>,
}
const FIRST: &str = "/book/a.vcf";
const SECOND: &str = "/book/b.vcf";
const CARD_A: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:نادية\r\nN:الهاشمي;نادية;;;\r\nEMAIL;TYPE=HOME:nadia@example.test\r\nTEL;TYPE=CELL:+966500000001\r\nX-SERVER:kept\r\nEND:VCARD\r\n";
const CARD_B: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:b\r\nFN:Nadia Hashimi\r\nEMAIL:nadia@example.test\r\nEMAIL;TYPE=WORK:work@example.test\r\nTEL;TYPE=WORK,VOICE:+966110000002\r\nADR;TYPE=HOME:;;١٢ شارع العليا;الرياض;;12211;السعودية\r\nORG:Oasis;Engineering\r\nTITLE:Lead\r\nBDAY:1990-05-17\r\nNOTE:ملاحظة سرية\r\nEND:VCARD\r\n";

type Shared = Arc<Mutex<Book>>;
type Log = Arc<Mutex<Vec<Request>>>;
fn book_server() -> (String, Log, Shared) {
    let book: Shared = Arc::default();
    book.lock().unwrap().cards = BTreeMap::from([
        (FIRST.to_owned(), (1, CARD_A.to_owned())),
        (SECOND.to_owned(), (1, CARD_B.to_owned())),
    ]);
    let state = book.clone();
    let (url, log) = http_with_headers(move |r| {
        let mut book = state.lock().unwrap();
        let tag = |path: &str, version: u32| format!("\"{}-{version}\"", &path[6..7]);
        let current = book.cards.get(&r.path).cloned();
        let named = current.as_ref().map(|(v, _)| tag(&r.path, *v));
        let matches = named
            .as_ref()
            .is_some_and(|t| r.headers.to_lowercase().contains(&format!("if-match: {t}")));
        match r.method.as_str() {
            "REPORT" => {
                let mut xml = String::from(
                    r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">"#,
                );
                for (path, (version, card)) in &book.cards {
                    xml.push_str(&format!("<response><href>{path}</href><propstat><prop><getetag>{}</getetag><c:address-data>{card}</c:address-data></prop></propstat></response>", tag(path, *version)));
                }
                (207, vec![], xml + "</multistatus>")
            }
            "GET" => match current {
                Some((_, card)) => (200, vec![("ETag".into(), named.unwrap())], card),
                None => (404, vec![], String::new()),
            },
            "PUT" if matches => {
                let version = current.unwrap().0 + 1;
                let drops = book.drops;
                let card = r
                    .body
                    .split_inclusive("\r\n")
                    .filter(|line| drops.is_none_or(|d| !line.starts_with(d)))
                    .collect();
                book.cards.insert(r.path.clone(), (version, card));
                if let Some(other) = book.touched.take() {
                    book.cards.get_mut(other).unwrap().0 += 1;
                }
                // Like many servers, this one does not name the new version.
                (204, vec![], String::new())
            }
            "DELETE" if matches => {
                book.cards.remove(&r.path);
                (204, vec![], String::new())
            }
            _ => (412, vec![], String::new()),
        }
    });
    (url, log, book)
}
struct Fixture {
    tmp: tempfile::TempDir,
    store: Store,
    url: String,
    log: Log,
    book: Shared,
}
impl Fixture {
    fn new() -> Self {
        let (url, log, book) = book_server();
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        store
            .save_config("dav", &json!({"provider":"imap","id":"dav","username":"u","password":"p","carddavUrl":format!("{url}/book/")}))
            .unwrap();
        let fixture = Self {
            tmp,
            store,
            url,
            log,
            book,
        };
        fixture.refresh();
        fixture
    }
    fn refresh(&self) {
        let request = json!({"op":"refresh-organizer","kind":"people"});
        jobs::execute(&self.store, "dav", request).unwrap();
    }
    fn id(&self, path: &str) -> String {
        format!("dav:{}{path}", self.url)
    }
    fn record(&self, path: &str) -> Option<Value> {
        self.store
            .record_if_present("dav", "people", &self.id(path))
            .unwrap()
    }
    fn count(&self) -> usize {
        self.store
            .items("dav", "people", "", 0, &|| false)
            .unwrap()
            .len()
    }
    /// The request the merge preview sends once the user confirms it.
    fn merge(&self) -> Result<Value> {
        let source = self.record(SECOND).unwrap();
        let contact = json!({
            "displayName":"نادية","companyName":"Oasis","department":"Engineering","jobTitle":"Lead",
            "emailAddresses":[{"address":"nadia@example.test"},{"address":"work@example.test"}],
            "mobilePhone":"+966500000001","businessPhones":["+966110000002"],"homePhones":[],
            "homeAddress":source["homeAddress"],"birthday":"1990-05-17T00:00:00Z",
            "categories":[],"personalNotes":"ملاحظة سرية"
        });
        let request = json!({"op":"item","kind":"people","body":{"id":self.id(FIRST),"contact":contact,"mergeSource":source}});
        jobs::execute(&self.store, "dav", request)
    }
    fn methods(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter()
            .map(|r| r.method.clone())
            .filter(|m| m != "REPORT")
            .collect()
    }
}

#[test]
fn a_merge_writes_every_field_checks_it_then_deletes_the_duplicate_for_good() {
    let f = Fixture::new();
    assert_eq!(f.count(), 2);
    let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(f.tmp.path()).unwrap();
    tracing::subscriber::with_default(sub, || f.merge()).unwrap();

    assert_eq!(f.methods(), ["PUT", "GET", "DELETE"]);
    let log = f.log.lock().unwrap().clone();
    let put = log.iter().find(|r| r.method == "PUT").unwrap();
    assert!(put.headers.to_lowercase().contains("if-match: \"a-1\""));
    let sent = put.body.replace("\r\n ", "");
    for line in [
        "UID:a",
        "N:الهاشمي;نادية;;;",
        "X-SERVER:kept",
        "EMAIL;TYPE=HOME:nadia@example.test",
        "work@example.test",
        "TEL;TYPE=CELL:+966500000001",
        "+966110000002",
        "١٢ شارع العليا;الرياض;;12211;السعودية",
        "ORG:Oasis;Engineering",
        "TITLE:Lead",
        "BDAY:1990-05-17",
        "NOTE:ملاحظة سرية",
    ] {
        assert!(sent.contains(line), "no {line} in {sent}");
    }
    let delete = log.iter().find(|r| r.method == "DELETE").unwrap();
    assert_eq!(delete.path, SECOND);
    assert!(delete.headers.to_lowercase().contains("if-match: \"b-1\""));
    assert_eq!(f.record(FIRST).unwrap()["davEtag"], "\"a-2\"");

    f.refresh();
    assert_eq!(f.count(), 1, "the duplicate must not come back");
    let saved = f.record(FIRST).unwrap();
    assert_eq!(saved["emailAddresses"].as_array().unwrap().len(), 2);
    assert_eq!(saved["businessPhones"], json!(["+966110000002"]));
    assert_eq!(saved["homeAddress"]["city"], "الرياض");
    assert_eq!(saved["birthday"], "1990-05-17T00:00:00Z");
    assert_eq!(saved["personalNotes"], "ملاحظة سرية");
    assert!(f.record(SECOND).is_none());

    let log = std::fs::read_to_string(f.tmp.path().join("logs").join("bareed.log")).unwrap();
    assert!(log.contains("event=contacts.merged"), "{log}");
    assert!(log.contains("remote=\"true\""), "{log}");
    for leaked in ["nadia", "نادية", "سرية", "+966", "example.test", "/book/"] {
        assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
    }
}

#[test]
fn a_server_that_drops_a_merged_field_never_loses_the_duplicate() {
    for dropped in ["TEL;TYPE=WORK", "NOTE", "ADR"] {
        let f = Fixture::new();
        f.book.lock().unwrap().drops = Some(dropped);
        assert!(f.merge().is_err(), "{dropped}");
        assert!(!f.methods().contains(&"DELETE".to_owned()), "{dropped}");
        assert_eq!(f.book.lock().unwrap().cards.len(), 2);
        assert!(f.record(SECOND).is_some());
    }
}

#[test]
fn a_duplicate_edited_on_another_device_is_not_deleted() {
    let f = Fixture::new();
    f.book.lock().unwrap().touched = Some(SECOND);
    assert!(f.merge().is_err());
    assert_eq!(f.book.lock().unwrap().cards.len(), 2);
    assert!(f.record(SECOND).is_some());
}

#[test]
fn a_duplicate_without_a_known_version_is_read_again_before_deletion() {
    let f = Fixture::new();
    let mut contact = f.record(SECOND).unwrap();
    contact["jobTitle"] = json!("Lead");
    let request = json!({"op":"item","kind":"people","body":{"id":f.id(SECOND),"contact":contact}});
    // The server answers this edit without naming the new version.
    jobs::execute(&f.store, "dav", request).unwrap();
    assert!(f.record(SECOND).unwrap()["davEtag"].is_null());
    f.merge().unwrap();
    assert_eq!(f.methods(), ["PUT", "PUT", "GET", "GET", "DELETE"]);
    let log = f.log.lock().unwrap();
    let delete = log.last().unwrap();
    assert!(delete.headers.to_lowercase().contains("if-match: \"b-2\""));
}

#[test]
fn a_merge_of_a_changed_contact_writes_nothing() {
    let f = Fixture::new();
    let mut source = f.record(SECOND).unwrap();
    source["companyName"] = json!("Changed since the preview");
    let body =
        json!({"id":f.id(FIRST),"contact":f.record(FIRST).unwrap(),"mergeSource":source.clone()});
    let request = json!({"op":"item","kind":"people","body":body});
    assert!(jobs::execute(&f.store, "dav", request).is_err());
    assert!(f.methods().is_empty(), "{:?}", f.methods());
}

#[test]
fn a_short_edit_keeps_what_it_does_not_name() {
    let f = Fixture::new();
    // A record cached before Bareed read more than three fields.
    let mut old = f.record(SECOND).unwrap();
    old.as_object_mut()
        .unwrap()
        .retain(|key, _| matches!(key.as_str(), "id" | "displayName" | "davCard" | "davEtag"));
    old["emailAddresses"] = json!([{"address":"nadia@example.test"}]);
    f.store.save_item("dav", "people", old).unwrap();
    let body =
        json!({"id":f.id(SECOND),"name":"ندى","email":"nadia@example.test","company":"Oasis"});
    let request = json!({"op":"item","kind":"people","body":body});
    jobs::execute(&f.store, "dav", request).unwrap();
    let book = f.book.lock().unwrap();
    let card = book.cards[SECOND].1.replace("\r\n ", "");
    for kept in [
        "FN:ندى",
        "EMAIL;TYPE=WORK:work@example.test",
        "TEL;TYPE=WORK,VOICE:+966110000002",
        "ORG:Oasis",
        "TITLE:Lead",
        "BDAY:1990-05-17",
        "NOTE:ملاحظة سرية",
    ] {
        assert!(card.contains(kept), "no {kept} in {card}");
    }
}
