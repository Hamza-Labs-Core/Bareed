//! Contacts keep every field through files and CardDAV. The fixtures are
//! stored People records, the shape the rest of the app reads.
use super::*;
use crate::{
    jobs,
    provider::fixtures::{http, http_with_headers, Request},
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
    /// How reads name a card's version.
    tags: Tags,
    /// The answer to a deletion. After 404 and 410 the card is gone.
    deletion: Option<u16>,
    /// What the server writes differently in the cards it stores.
    rewrites: Vec<(&'static str, &'static str)>,
}
#[derive(Default, Clone, Copy)]
enum Tags {
    #[default]
    Strong,
    Weak,
    Missing,
}
const FIRST: &str = "/book/a.vcf";
const SECOND: &str = "/book/b.vcf";
const CARD_A: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:نادية\r\nN:الهاشمي;نادية;;;\r\nEMAIL;TYPE=HOME:nadia@example.test\r\nTEL;TYPE=CELL:+966500000001\r\nX-SERVER:kept\r\nEND:VCARD\r\n";
const CARD_B: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:b\r\nFN:Nadia Hashimi\r\nEMAIL:nadia@example.test\r\nEMAIL;TYPE=WORK:work@example.test\r\nTEL;TYPE=WORK,VOICE:+966110000002\r\nADR;TYPE=HOME:;;١٢ شارع العليا;الرياض;;12211;السعودية\r\nORG:Oasis;Engineering\r\nTITLE:Lead\r\nBDAY:1990-05-17\r\nNOTE:ملاحظة سرية\r\nEND:VCARD\r\n";

type Shared = Arc<Mutex<Book>>;
type Log = Arc<Mutex<Vec<Request>>>;
fn book_server(first: &str, second: &str) -> (String, Log, Shared) {
    let book: Shared = Arc::default();
    book.lock().unwrap().cards = BTreeMap::from([
        (FIRST.to_owned(), (1, first.to_owned())),
        (SECOND.to_owned(), (1, second.to_owned())),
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
        let new = current.is_none() && r.headers.to_lowercase().contains("if-none-match: *");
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
                Some((_, card)) => {
                    let named = named.unwrap();
                    let headers = match book.tags {
                        Tags::Strong => vec![("ETag".into(), named)],
                        Tags::Weak => vec![("ETag".into(), format!("W/{named}"))],
                        Tags::Missing => vec![],
                    };
                    (200, headers, card)
                }
                None => (book.deletion.unwrap_or(404), vec![], String::new()),
            },
            "PUT" if matches || new => {
                let version = current.map_or(1, |(v, _)| v + 1);
                let drops = book.drops;
                let mut body = r.body.replace("\r\n ", "");
                for (from, to) in &book.rewrites {
                    body = body.replace(from, to);
                }
                let card = body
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
            "DELETE" if book.deletion.is_some() => {
                let status = book.deletion.unwrap();
                if status != 412 {
                    book.cards.remove(&r.path);
                }
                (status, vec![], String::new())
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
        Self::with(CARD_A, CARD_B)
    }
    fn with(first: &str, second: &str) -> Self {
        let (url, log, book) = book_server(first, second);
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
    fn preview(&self) -> Value {
        let (primary, source) = (self.record(FIRST).unwrap(), self.record(SECOND).unwrap());
        let contact = merge_records(&hydrated(&primary), &hydrated(&source));
        json!({"id":self.id(FIRST),"contact":contact,"mergePrimary":primary,"mergeSource":source})
    }
    fn send(&self, body: Value) -> Result<Value> {
        let request = json!({"op":"item","kind":"people","body":body});
        jobs::execute(&self.store, "dav", request)
    }
    fn merge(&self) -> Result<Value> {
        self.send(self.preview())
    }
    /// Stores a record as an older version did: three fields and the card.
    fn make_legacy(&self, path: &str) {
        let mut old = self.record(path).unwrap();
        old["emailAddresses"] = json!([old["emailAddresses"][0]]);
        old.as_object_mut().unwrap().retain(|key, _| {
            let kept = ["id", "displayName", "companyName", "emailAddresses"];
            kept.contains(&key.as_str()) || key.starts_with("dav")
        });
        self.store.save_item("dav", "people", old).unwrap();
    }
    fn change(&self, path: &str, key: &str, value: Value) {
        let mut record = self.record(path).unwrap();
        record[key] = value;
        self.store.save_item("dav", "people", record).unwrap();
    }
    /// The duplicate is still on the server and on this computer.
    fn assert_kept(&self, case: &str) {
        assert!(
            self.book.lock().unwrap().cards.contains_key(SECOND),
            "{case}"
        );
        assert!(self.record(SECOND).is_some(), "{case}");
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
    // Neither the answer to this edit nor a read of the card names its version.
    f.book.lock().unwrap().tags = Tags::Missing;
    jobs::execute(&f.store, "dav", request).unwrap();
    assert!(f.record(SECOND).unwrap()["davEtag"].is_null());
    f.book.lock().unwrap().tags = Tags::Strong;
    f.merge().unwrap();
    let asked = ["PUT", "GET", "PUT", "GET", "GET", "DELETE"];
    assert_eq!(f.methods(), asked);
    let log = f.log.lock().unwrap();
    let delete = log.last().unwrap();
    assert!(delete.headers.to_lowercase().contains("if-match: \"b-2\""));
}

#[test]
fn a_merge_of_a_changed_contact_writes_nothing() {
    let f = Fixture::new();
    let mut source = f.record(SECOND).unwrap();
    source["companyName"] = json!("Changed since the preview");
    let mut body = f.preview();
    body["mergeSource"] = source;
    assert!(f.send(body).is_err());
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

const RETAINED: &str = "The merged contact was saved, but the duplicate could not be removed safely. Refresh and review duplicates again.";

#[test]
fn a_duplicate_is_never_deleted_without_a_strong_version() {
    let weak = json!("W/\"b-1\"");
    for (tags, cached, reason) in [
        (Tags::Missing, Value::Null, "missing_etag"),
        (Tags::Missing, weak.clone(), "missing_etag"),
        (Tags::Weak, Value::Null, "weak_etag"),
        (Tags::Weak, weak, "weak_etag"),
    ] {
        let f = Fixture::new();
        f.change(SECOND, "davEtag", cached);
        f.book.lock().unwrap().tags = tags;
        let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(f.tmp.path()).unwrap();
        let failed = tracing::subscriber::with_default(sub, || f.merge()).unwrap_err();
        assert_eq!(failed.to_string(), i18n::tr(RETAINED));
        assert_eq!(f.methods(), ["PUT", "GET", "GET"], "{reason}");
        f.assert_kept(reason);
        let survivor = f.record(FIRST).unwrap();
        assert_eq!(survivor["businessPhones"], json!(["+966110000002"]));

        let log = std::fs::read_to_string(f.tmp.path().join("logs").join("bareed.log")).unwrap();
        for expected in [
            "event=carddav.delete_refused",
            &format!("reason=\"{reason}\""),
            "event=contacts.merge_duplicate_retained",
        ] {
            assert!(log.contains(expected), "no {expected}: {log}");
        }
        for leaked in ["nadia", "نادية", "+966", "example.test", "/book/", "b-1"] {
            assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
        }
    }
}

#[test]
fn a_refused_deletion_keeps_the_duplicate_and_a_finished_one_does_not() {
    let f = Fixture::new();
    f.book.lock().unwrap().deletion = Some(412);
    assert_eq!(f.merge().unwrap_err().to_string(), i18n::tr(RETAINED));
    assert_eq!(f.methods(), ["PUT", "GET", "DELETE"]);
    f.assert_kept("412");

    for status in [404, 410] {
        let f = Fixture::new();
        f.book.lock().unwrap().deletion = Some(status);
        f.merge().unwrap();
        assert_eq!(f.methods(), ["PUT", "GET", "DELETE"]);
        assert!(f.record(SECOND).is_none(), "{status}");

        // Gone before Bareed could read which version it was.
        let f = Fixture::new();
        f.change(SECOND, "davEtag", Value::Null);
        {
            let mut book = f.book.lock().unwrap();
            book.cards.remove(SECOND);
            book.deletion = Some(status);
        }
        f.merge().unwrap();
        assert_eq!(f.methods(), ["PUT", "GET", "GET"]);
        assert!(f.record(SECOND).is_none(), "{status}");
    }
}

/// Two cards of one person, with a field of every kind between them.
const RICH_A: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:نادية\r\nEMAIL:nadia@example.test\r\nEMAIL:second@example.test\r\nTEL;TYPE=CELL:+966500000001\r\nTITLE:Lead\r\nCATEGORIES:Clients\r\nNOTE:First\r\nEND:VCARD\r\n";
const RICH_B: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:b\r\nFN:نادية\r\nEMAIL:nadia@example.test\r\nEMAIL:work@example.test\r\nTEL;TYPE=WORK,VOICE:+966110000002\r\nTEL;TYPE=WORK,FAX:+966110000007\r\nADR;TYPE=HOME:;;١٢ شارع العليا;الرياض;;12211;السعودية\r\nORG:Oasis;Engineering\r\nBDAY:1990-05-17\r\nURL:https://example.test/n\r\nCATEGORIES:عملاء\r\nNOTE:ملاحظة\r\nEND:VCARD\r\n";

#[test]
fn contacts_cached_by_an_older_version_merge_with_everything_on_their_cards() {
    let f = Fixture::with(RICH_A, RICH_B);
    f.make_legacy(FIRST);
    f.make_legacy(SECOND);
    let body = f.preview();
    let contact = &body["contact"];
    assert_eq!(contact["emailAddresses"].as_array().unwrap().len(), 3);
    assert_eq!(contact["mobilePhone"], "+966500000001");
    assert_eq!(contact["businessPhones"], json!(["+966110000002"]));
    assert_eq!(contact["morePhones"][0]["type"], "workFax");
    assert_eq!(contact["homeAddress"]["city"], "الرياض");
    assert_eq!(contact["companyName"], "Oasis");
    assert_eq!(contact["department"], "Engineering");
    assert_eq!(contact["jobTitle"], "Lead");
    assert_eq!(contact["birthday"], "1990-05-17T00:00:00Z");
    assert_eq!(contact["businessHomePage"], "https://example.test/n");
    assert_eq!(contact["categories"], json!(["Clients", "عملاء"]));
    assert_eq!(contact["personalNotes"], "First\nملاحظة");

    let previewed = Contact::from_item(contact);
    f.send(body).unwrap();
    assert_eq!(f.methods(), ["PUT", "GET", "DELETE"]);
    f.refresh();
    assert_eq!(f.count(), 1);
    assert_eq!(Contact::from_item(&f.record(FIRST).unwrap()), previewed);
}

#[test]
fn a_merge_that_never_saw_the_whole_cards_sends_nothing() {
    let f = Fixture::with(RICH_A, RICH_B);
    f.make_legacy(FIRST);
    f.make_legacy(SECOND);
    let mut body = f.preview();
    body["contact"] = merge_records(&body["mergePrimary"], &body["mergeSource"]);
    let failed = f.send(body).unwrap_err().to_string();
    assert_eq!(
        failed,
        i18n::tr("Contact changed. Review duplicates again.")
    );
    assert!(f.methods().is_empty());
    assert_eq!(f.count(), 2);
}

#[test]
fn details_an_older_version_kept_only_on_this_computer_reach_the_server() {
    // It showed what the user typed as saved, but the card never held it.
    let f = Fixture::new();
    f.change(FIRST, "jobTitle", json!("Director"));
    f.change(FIRST, "homePhones", json!(["+966110000009"]));
    f.merge().unwrap();
    f.refresh();
    let saved = f.record(FIRST).unwrap();
    assert_eq!(saved["jobTitle"], "Director");
    assert_eq!(saved["homePhones"], json!(["+966110000009"]));
}

#[test]
fn a_merge_needs_the_surviving_contact_as_it_was_previewed() {
    for (key, value) in [
        ("davEtag", json!("\"a-2\"")),
        ("companyName", json!("Changed since the preview")),
    ] {
        let f = Fixture::new();
        let body = f.preview();
        f.change(FIRST, key, value);
        let before = (f.record(FIRST), f.record(SECOND));
        let failed = f.send(body).unwrap_err().to_string();
        assert_eq!(
            failed,
            i18n::tr("Contact changed. Review duplicates again.")
        );
        assert!(f.methods().is_empty(), "{key}");
        assert_eq!((f.record(FIRST), f.record(SECOND)), before);
    }
    let f = Fixture::new();
    let mut body = f.preview();
    body.as_object_mut().unwrap().remove("mergePrimary");
    assert!(f.send(body).is_err());
    assert!(f.methods().is_empty());
    f.assert_kept("no primary");
}

#[test]
fn a_server_that_changes_what_a_merged_detail_is_never_loses_the_duplicate() {
    for (from, to) in [
        ("CATEGORIES:Clients,عملاء\r\n", ""),
        ("CATEGORIES:Clients,عملاء", "CATEGORIES:Clients"),
        ("TEL;TYPE=WORK,FAX:", "TEL;TYPE=WORK:"),
        ("TEL;TYPE=WORK,FAX:", "TEL:"),
        ("TEL;TYPE=CELL:", "TEL:"),
        ("ADR;TYPE=HOME:", "ADR;TYPE=WORK:"),
        ("ADR;TYPE=HOME:", "ADR:"),
    ] {
        let f = Fixture::with(RICH_A, RICH_B);
        f.book.lock().unwrap().rewrites = vec![(from, to)];
        assert!(f.merge().is_err(), "{from} -> {to}");
        assert_eq!(f.methods(), ["PUT", "GET"], "{from} -> {to}");
        f.assert_kept(from);
    }
}

#[test]
fn a_server_that_only_words_a_card_its_own_way_can_merge() {
    let f = Fixture::with(RICH_A, RICH_B);
    f.book.lock().unwrap().rewrites = vec![
        ("TEL;TYPE=WORK,VOICE:", "TEL;TYPE=work:"),
        ("TEL;TYPE=CELL:", "TEL;TYPE=\"voice,cell\";PREF=1:"),
        ("ADR;TYPE=HOME:", "ADR;TYPE=home,postal,intl:"),
        ("CATEGORIES:Clients,عملاء", "CATEGORIES:عملاء,clients"),
    ];
    f.merge().unwrap();
    assert_eq!(f.methods(), ["PUT", "GET", "DELETE"]);
    let book = f.book.lock().unwrap();
    let stored = &book.cards[FIRST].1;
    assert!(stored.contains("home,postal,intl") && stored.contains("PREF=1"));
}

#[test]
fn a_contact_without_email_is_saved_listed_and_never_suggested() {
    let f = Fixture::new();
    let contact = json!({"displayName":"Reception","emailAddresses":[],"companyName":"","businessPhones":["+44 20 7946 0000"]});
    for account in [crate::calendar::LOCAL, "dav"] {
        let request = json!({"op":"item","kind":"people","body":{"name":"Reception","email":"","contact":contact}});
        jobs::execute(&f.store, account, request).unwrap();
        let rows = f
            .store
            .items(account, "people", "7946", 0, &|| false)
            .unwrap();
        assert_eq!(rows.len(), 1, "{account}");
        assert_eq!(rows[0].subtitle, "+44 20 7946 0000");
        assert_eq!(rows[0].address, "", "a number is not an email address");
        let saved = f.store.record(account, "people", &rows[0].id).unwrap();
        assert_eq!(saved["businessPhones"], contact["businessPhones"]);
        let suggested = f
            .store
            .autocomplete_people_with_eligibility(account, "recep", 10)
            .unwrap();
        assert!(suggested.is_empty(), "{account}");
    }
    let fax = json!({"morePhones":[{"type":"workFax","number":"12"}],"mobilePhone":""});
    assert_eq!(shown_address(&fax), "12");
    assert_eq!(shown_address(&json!({})), "");
}

#[test]
fn csv_files_of_other_programs_are_read() {
    let owa = "\u{feff}First Name,Last Name,Email Address,Email 2 Address,Email 3 Address,Mobile Phone\r\n\
        ندى,علي,one@example.test,two@example.test,three@example.test,333\r\n";
    assert_eq!(
        items(&csv(owa).unwrap()),
        [json!({
            "displayName":"ندى علي","companyName":"","mobilePhone":"333",
            "emailAddresses":[{"address":"one@example.test"},{"address":"two@example.test"},{"address":"three@example.test"}]
        })]
    );
    let google = "First Name,Last Name,Name Suffix,Organization 1 - Name,Organization 1 - Title,Organization 1 - Department,E-mail 1 - Label,E-mail 1 - Value,E-mail 2 - Value,Phone 1 - Label,Phone 1 - Value,Website 1 - Value\r\n\
        Sam,Lee,Jr.,Contoso,Manager,Sales,* Work,sam@example.test ::: sam.lee@example.test,other@example.test,Work,111 ::: 222,https://example.test\r\n";
    assert_eq!(
        items(&csv(google).unwrap()),
        [json!({
            "displayName":"Sam Lee Jr.","companyName":"Contoso","jobTitle":"Manager","department":"Sales",
            "emailAddresses":[{"address":"sam@example.test"},{"address":"sam.lee@example.test"},{"address":"other@example.test"}],
            "morePhones":[{"type":"other","number":"111"},{"type":"other","number":"222"}],
            "businessHomePage":"https://example.test"
        })]
    );
    let thunderbird = "First Name,Last Name,Display Name,Primary Email,Secondary Email,Work Phone,Home Phone,Fax Number,Pager Number,Mobile Number,Home Address,Home Address 2,Home City,Home State,Home ZipCode,Home Country,Work Address,Work City,Organization\r\n\
        Mona,Said,,mona@example.test,m@example.test,111,222,333,444,555,1 High St,Flat 2,Leeds,,LS1,UK,9 Low St,York,Acme\r\n\
        Omar,Ali,عمر,omar@example.test,,,,,,,,,,,,,,,\r\n";
    let rows = items(&csv(thunderbird).unwrap());
    assert_eq!(
        rows[0],
        json!({
            "displayName":"Mona Said","companyName":"Acme",
            "emailAddresses":[{"address":"mona@example.test"},{"address":"m@example.test"}],
            "mobilePhone":"555","businessPhones":["111"],"homePhones":["222"],
            "morePhones":[{"type":"otherFax","number":"333"},{"type":"pager","number":"444"}],
            "homeAddress":{"street":"1 High St\nFlat 2","city":"Leeds","postalCode":"LS1","countryOrRegion":"UK"},
            "businessAddress":{"street":"9 Low St","city":"York"}
        })
    );
    assert_eq!(rows[1]["displayName"], "عمر");
}

#[test]
fn csv_files_need_a_name_and_one_way_to_reach_people() {
    let phones = csv("Name,Phone,Categories\r\nReception,+44 20,Red;Blue;Red\r\n").unwrap();
    assert_eq!(phones[0].phones[0].number, "+44 20");
    assert_eq!(phones[0].categories, ["Red", "Blue"]);
    let places = csv("Name,Home City\r\nسامي,القاهرة\r\n").unwrap();
    assert_eq!(places[0].item()["homeAddress"]["city"], "القاهرة");
    for rows in [phones, places] {
        assert_eq!(preview(rows, &[]).unwrap().0.len(), 1);
    }
    assert!(csv("Name,Company\r\nSam,Acme\r\n").is_err());
    assert!(csv("Company,Email\r\nAcme,a@example.test\r\n").is_err());
}

/// The lines of a card that hold a birthday.
fn birthday_lines(card: &str) -> Vec<String> {
    card.replace("\r\n ", "")
        .lines()
        .filter(|l| l.contains("BDAY"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn birthdays_without_a_year_or_a_date_are_valid_in_both_versions() {
    let cases = [
        ("1990-05-17", "BDAY:1990-05-17", "BDAY:19900517"),
        (
            "--05-17",
            "BDAY;X-APPLE-OMIT-YEAR=1604:1604-05-17",
            "BDAY:--0517",
        ),
        (
            "--02-29",
            "BDAY;X-APPLE-OMIT-YEAR=1604:1604-02-29",
            "BDAY:--0229",
        ),
        (
            "circa 1960, في الربيع",
            "X-BAREED-BDAY-TEXT:circa 1960\\, في الربيع",
            "BDAY;VALUE=text:circa 1960\\, في الربيع",
        ),
        (
            "--13-40",
            "X-BAREED-BDAY-TEXT:--13-40",
            "BDAY;VALUE=text:--13-40",
        ),
    ];
    for version in ["3.0", "4.0"] {
        let line = |case: &(&str, &'static str, &'static str)| {
            if version == "3.0" {
                case.1
            } else {
                case.2
            }
        };
        let empty = format!("BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Nadia\r\nEND:VCARD\r\n");
        let text_only = |case: &(&str, &str, &str)| case.2.contains("VALUE=text");
        for case in &cases {
            let mut contact = cards(&empty).unwrap().remove(0);
            contact.birthday = case.0.to_owned();
            contact.birthday_text = text_only(case);
            let text = card(&contact, &empty);
            assert_eq!(birthday_lines(&text), [line(case)], "{version}");
            assert_eq!(cards(&text).unwrap()[0].birthday, case.0, "{version}");
            assert_eq!(Contact::from_item(&contact.item()), contact);
            for next in &cases {
                contact.birthday = next.0.to_owned();
                contact.birthday_text = text_only(next);
                let text = card(&contact, &text);
                assert_eq!(birthday_lines(&text), [line(next)], "from {}", case.0);
            }
            contact.birthday.clear();
            assert!(birthday_lines(&card(&contact, &text)).is_empty());
        }
    }
}

#[test]
fn birthdays_of_other_programs_are_read() {
    let read = |lines: &str| {
        let text = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nadia\r\n{lines}\r\nEND:VCARD\r\n");
        cards(&text).unwrap().remove(0).birthday
    };
    assert_eq!(read("BDAY:--0517"), "--05-17");
    assert_eq!(read("BDAY;VALUE=date:--05-17"), "--05-17");
    let apple = "BDAY;VALUE=date;X-APPLE-OMIT-YEAR=1604:1604-05-17";
    assert_eq!(read(apple), "--05-17");
    // Only the year the parameter names is left out.
    assert_eq!(read("BDAY;X-APPLE-OMIT-YEAR=1604:1990-05-17"), "1990-05-17");
    for both in [
        "BDAY:1990-05-17\r\nX-BAREED-BDAY-TEXT:spring",
        "X-BAREED-BDAY-TEXT:spring\r\nBDAY:1990-05-17",
    ] {
        assert_eq!(read(both), "1990-05-17");
    }
}

#[test]
fn clearing_details_only_the_card_showed_removes_them_from_the_server() {
    let card = RICH_A
        .replace("EMAIL:nadia@", "EMAIL:Nadia@")
        .replace("EMAIL:second@example.test", "EMAIL:Second@Example.test");
    let f = Fixture::with(&card, RICH_B);
    f.make_legacy(FIRST);
    // Cached in another case than the card has.
    let cached = json!([{"address":"nadia@example.test"},{"address":"second@example.test"}]);
    f.change(FIRST, "emailAddresses", cached);

    // As the form does: complete the record, then clear what the user cleared.
    let mut contact = hydrated(&f.record(FIRST).unwrap());
    assert_eq!(contact["emailAddresses"].as_array().unwrap().len(), 2);
    assert_eq!(contact["jobTitle"], "Lead");
    contact["emailAddresses"] = json!([contact["emailAddresses"][0]]);
    for key in ["jobTitle", "mobilePhone", "personalNotes"] {
        contact[key] = json!("");
    }
    f.send(json!({"id":f.id(FIRST),"contact":contact})).unwrap();
    let book = f.book.lock().unwrap();
    let stored = &book.cards[FIRST].1;
    for gone in ["TITLE", "TEL", "NOTE"] {
        assert!(!stored.contains(gone), "{gone} in {stored}");
    }
    assert!(!stored.to_lowercase().contains("second@"), "{stored}");
    assert!(stored.to_lowercase().contains("email:nadia@example.test"));
    assert!(stored.contains("CATEGORIES:Clients"), "{stored}");
}

#[test]
fn a_favorite_only_the_card_knew_can_be_unmarked() {
    let starred = "CATEGORIES:Clients,Bareed Favorite";
    let f = Fixture::with(&RICH_A.replace("CATEGORIES:Clients", starred), RICH_B);
    f.make_legacy(FIRST);
    let mut contact = hydrated(&f.record(FIRST).unwrap());
    assert_eq!(contact["categories"], json!(["Clients", "Bareed Favorite"]));
    contact["categories"] = json!(["Clients"]);
    f.send(json!({"id":f.id(FIRST),"contact":contact})).unwrap();
    let book = f.book.lock().unwrap();
    let stored = &book.cards[FIRST].1;
    assert!(stored.contains("CATEGORIES:Clients\r\n"), "{stored}");
    assert!(stored.contains("TITLE:Lead") && stored.contains("NOTE:First"));
}

#[test]
fn details_saved_here_win_over_the_card_and_neither_is_lost() {
    let f = Fixture::with(RICH_A, RICH_B);
    f.make_legacy(FIRST);
    f.change(FIRST, "jobTitle", json!("Director"));
    f.change(FIRST, "personalNotes", json!("Local note"));
    f.change(FIRST, "mobilePhone", json!("+966500000008"));
    let whole = hydrated(&f.record(FIRST).unwrap());
    assert_eq!(whole["jobTitle"], "Director");
    assert_eq!(whole["mobilePhone"], "+966500000008");
    assert_eq!(whole["personalNotes"], "Local note\nLead\nFirst");
    let card_phone = json!([{"type":"mobile","number":"+966500000001"}]);
    assert_eq!(whole["morePhones"], card_phone);

    f.merge().unwrap();
    f.refresh();
    let saved = f.record(FIRST).unwrap();
    assert_eq!(saved["jobTitle"], "Director");
    assert_eq!(saved["mobilePhone"], "+966500000008");
    assert_eq!(saved["morePhones"][0], card_phone[0]);
    let notes = saved["personalNotes"].as_str().unwrap();
    for kept in ["Local note", "Lead", "First", "ملاحظة"] {
        assert!(notes.contains(kept), "no {kept} in {notes}");
    }
}

#[test]
fn completing_a_contact_from_its_own_card_invents_nothing() {
    let f = Fixture::with(&RICH_A.replace("NOTE:First\r\n", ""), RICH_B);
    for path in [FIRST, SECOND] {
        let synced = f.record(path).unwrap();
        let whole = hydrated(&synced);
        assert_eq!(Contact::from_item(&whole), Contact::from_item(&synced));
        assert_eq!(whole["personalNotes"], synced["personalNotes"], "{path}");

        // Older versions read every unit of `ORG` as the company, and their
        // form stored an empty street for each address it did not know.
        f.make_legacy(path);
        for key in ["homeAddress", "businessAddress", "otherAddress"] {
            f.change(path, key, json!({"street":""}));
        }
        if path == SECOND {
            f.change(path, "companyName", json!("Oasis;Engineering"));
        }
        let whole = hydrated(&f.record(path).unwrap());
        assert_eq!(Contact::from_item(&whole), Contact::from_item(&synced));
    }
    // A short edit that repeats such a company does not change the card's.
    let body = json!({"id":f.id(SECOND),"name":"نادية","email":"nadia@example.test","company":"Oasis;Engineering"});
    f.send(body).unwrap();
    let book = f.book.lock().unwrap();
    assert!(book.cards[SECOND].1.contains("ORG:Oasis;Engineering\r\n"));
}

#[test]
fn a_duplicate_with_any_other_change_on_its_card_is_not_deleted() {
    for (from, to) in [
        ("UID:b", "UID:c"),
        ("UID:b", "UID:b\r\nPHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo="),
        ("UID:b", "UID:b\r\nX-SERVER:new"),
        ("TEL;TYPE=WORK,VOICE:", "TEL;TYPE=WORK;PREF=1:"),
    ] {
        let f = Fixture::new();
        f.change(SECOND, "davEtag", Value::Null);
        f.book.lock().unwrap().cards.get_mut(SECOND).unwrap().1 = CARD_B.replace(from, to);
        let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(f.tmp.path()).unwrap();
        let failed = tracing::subscriber::with_default(sub, || f.merge()).unwrap_err();
        assert_eq!(failed.to_string(), i18n::tr(RETAINED));
        assert_eq!(f.methods(), ["PUT", "GET", "GET"], "{to}");
        f.assert_kept(to);
        let log = std::fs::read_to_string(f.tmp.path().join("logs").join("bareed.log")).unwrap();
        assert!(log.contains("reason=\"changed\""), "{log}");
    }
}

#[test]
fn a_duplicate_its_server_only_wrote_out_differently_is_deleted() {
    let folded = CARD_B.replace("ملاحظة سرية", "ملاحظة\r\n  سرية");
    let moved = CARD_B
        .replace("TITLE:Lead\r\n", "")
        .replace("UID:b\r\n", "TITLE:Lead\r\nUID:b\r\n");
    let stamped = CARD_B.replace("UID:b", "UID:b\r\nREV:20261230T120000Z");
    for now in [CARD_B.replace("\r\n", "\n"), folded, moved, stamped] {
        assert!(same_card(&now, CARD_B) && now != CARD_B);
        let f = Fixture::new();
        f.change(SECOND, "davEtag", Value::Null);
        f.book.lock().unwrap().cards.get_mut(SECOND).unwrap().1 = now;
        f.merge().unwrap();
        assert_eq!(f.methods(), ["PUT", "GET", "GET", "DELETE"]);
        let log = f.log.lock().unwrap();
        let headers = log.last().unwrap().headers.to_lowercase();
        assert!(headers.contains("if-match: \"b-1\""));
    }
}

#[test]
fn exports_hold_everything_on_the_cards_of_older_contacts() {
    let f = Fixture::with(RICH_A, RICH_B);
    let whole = saved(&f.store, "dav").unwrap();
    assert_eq!(whole.len(), 2);
    f.make_legacy(FIRST);
    f.make_legacy(SECOND);
    let rows = saved(&f.store, "dav").unwrap();
    assert_eq!(rows, whole);
    for vcf in [true, false] {
        assert_eq!(parse(&export(&rows, vcf), vcf), whole, "vcf: {vcf}");
    }
}

#[test]
fn an_address_only_on_a_card_still_finds_the_duplicate() {
    let first = RICH_A.replace("FN:نادية", "FN:Nadia");
    let second = RICH_B
        .replace("EMAIL:nadia@example.test\r\n", "")
        .replace("EMAIL:work@", "EMAIL:second@");
    let f = Fixture::with(&first, &second);
    f.make_legacy(FIRST);
    f.make_legacy(SECOND);
    for (one, other) in [(FIRST, SECOND), (SECOND, FIRST)] {
        let found = f
            .store
            .possible_duplicates("dav", &f.record(one).unwrap())
            .unwrap();
        // As stored, for the check that nothing changed since the preview.
        assert_eq!(found, [f.record(other).unwrap()]);
    }
}

#[test]
fn a_birthday_with_more_than_a_date_stays_as_written() {
    for (line, text) in [
        (
            "BDAY;VALUE=text:1990-05-17 approximately",
            "1990-05-17 approximately",
        ),
        (
            "BDAY;value=\"TEXT\";X-APPLE-OMIT-YEAR=1990:1990-05-17 or so",
            "1990-05-17 or so",
        ),
        ("BDAY:1990-05-17 approximately", "1990-05-17 approximately"),
        ("BDAY:19900517 or 19900518", "19900517 or 19900518"),
        ("BDAY:1990-05-17?", "1990-05-17?"),
        ("BDAY:1990-05-17Tapprox", "1990-05-17Tapprox"),
        ("BDAY:1990-05-17T", "1990-05-17T"),
        ("BDAY:1990-05-17T25:00", "1990-05-17T25:00"),
        ("BDAY:1990-05-17T08:30Z then", "1990-05-17T08:30Z then"),
        ("BDAY:١٩٩٠-٠٥-١٧", "١٩٩٠-٠٥-١٧"),
        ("BDAY;VALUE=text:--0517", "--0517"),
    ] {
        for version in ["3.0", "4.0"] {
            let empty = format!("BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Nadia\r\nEND:VCARD\r\n");
            let given = empty.replace("END:", &format!("{line}\r\nEND:"));
            let contact = cards(&given).unwrap().remove(0);
            assert_eq!(contact.birthday, text, "{line}");
            assert_eq!(Contact::from_item(&contact.item()), contact);
            let written = cards(&card(&contact, &empty)).unwrap().remove(0);
            assert_eq!(written.birthday, text, "{line} in {version}");
        }
    }
}

#[test]
fn a_birthday_with_a_time_is_its_date() {
    for value in [
        "1990-05-17",
        "19900517",
        " 1990-05-17 ",
        "1990-05-17T00:00:00Z",
        "1990-05-17t08",
        "1990-05-17T08:30:00.000+03:00",
        "1990-05-17T08:30:00,5-03",
        "19900517T102000Z",
        "19900517T1020-0500",
    ] {
        let text =
            format!("BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Nadia\r\nBDAY:{value}\r\nEND:VCARD\r\n");
        assert_eq!(cards(&text).unwrap()[0].birthday, "1990-05-17", "{value}");
    }
}

#[test]
fn a_short_edit_keeps_details_of_the_card_that_differ_from_the_ones_saved_here() {
    // Older versions read every unit of `ORG` as the company.
    for (cached, typed) in [
        ("Oasis", "Oasis"),
        ("Oasis;Engineering", "Oasis;Engineering"),
        ("Saved here", "Oasis"),
    ] {
        let f = Fixture::new();
        f.make_legacy(SECOND);
        f.change(SECOND, "jobTitle", json!("Director"));
        f.change(SECOND, "companyName", json!(cached));
        let body =
            json!({"id":f.id(SECOND),"name":"ندى","email":"nadia@example.test","company":typed});
        f.send(body).unwrap();
        let book = f.book.lock().unwrap();
        let card = &book.cards[SECOND].1;
        for kept in [
            "FN:ندى\r\n",
            "TITLE:Director\r\n",
            "EMAIL:nadia@example.test\r\n",
            "EMAIL;TYPE=WORK:work@example.test\r\n",
            "TEL;TYPE=WORK,VOICE:+966110000002\r\n",
            "BDAY:1990-05-17\r\n",
            "ORG:Oasis;Engineering\r\n",
        ] {
            assert!(card.contains(kept), "no {kept} in {card}");
        }
        let note = card.lines().find(|l| l.starts_with("NOTE:")).unwrap();
        assert!(note.contains("ملاحظة سرية") && note.contains("Lead"));
    }
}

#[test]
fn a_short_edit_without_a_company_leaves_it_and_can_replace_the_first_address() {
    let f = Fixture::new();
    f.make_legacy(SECOND);
    let body = json!({"id":f.id(SECOND),"name":"ندى","email":"new@example.test"});
    f.send(body).unwrap();
    let saved = f.record(SECOND).unwrap();
    assert_eq!(
        saved["emailAddresses"],
        json!([{"address":"new@example.test"},{"address":"work@example.test"}])
    );
    assert_eq!(saved["companyName"], "Oasis");
    assert_eq!(saved["department"], "Engineering");
}

#[test]
fn a_mobile_number_and_an_address_that_differ_stay_a_number_and_an_address() {
    let card = RICH_A.replace("NOTE:", "ADR;TYPE=HOME:;;West;Giza;;;\r\nNOTE:");
    let edited = |clear: &[(&str, Value)]| {
        let f = Fixture::with(&card, RICH_B);
        f.make_legacy(FIRST);
        f.change(FIRST, "mobilePhone", json!("+966500000099"));
        let home = json!({"street":"East","city":"Cairo"});
        f.change(FIRST, "homeAddress", home.clone());
        let mut contact = hydrated(&f.record(FIRST).unwrap());
        assert_eq!(contact["mobilePhone"], "+966500000099");
        assert_eq!(
            contact["morePhones"],
            json!([{"type":"mobile","number":"+966500000001"}])
        );
        assert_eq!(contact["homeAddress"], home);
        assert_eq!(
            contact["moreAddresses"],
            json!([{"type":"home","street":"West","city":"Giza"}])
        );
        assert_eq!(contact["personalNotes"], "First");
        for (key, value) in clear {
            contact[*key] = value.clone();
        }
        f.send(json!({"id":f.id(FIRST),"contact":contact})).unwrap();
        let stored = f.book.lock().unwrap().cards[FIRST].1.clone();
        assert!(stored.contains("NOTE:First\r\n"), "{stored}");
        for place in [
            "ADR;TYPE=HOME:;;East;Cairo;;;\r\n",
            "ADR;TYPE=HOME:;;West;Giza;;;\r\n",
        ] {
            assert!(stored.contains(place), "no {place} in {stored}");
        }
        f.refresh();
        (stored, f.record(FIRST).unwrap())
    };
    let (stored, saved) = edited(&[("mobilePhone", json!(""))]);
    assert!(!stored.contains("+966500000099"), "{stored}");
    assert_eq!(stored.matches("+966500000001").count(), 1, "{stored}");
    assert_eq!(saved["mobilePhone"], "+966500000001");
    assert!(saved["morePhones"].is_null());

    let (stored, _) = edited(&[("mobilePhone", json!("")), ("morePhones", json!([]))]);
    assert!(!stored.contains("TEL"), "{stored}");
}

#[test]
fn a_merge_lists_each_number_and_address_once() {
    let a = json!({
        "displayName":"Nadia","mobilePhone":"1","homeAddress":{"street":"East"},
        "morePhones":[{"type":"mobile","number":"2"}],
        "moreAddresses":[{"type":"home","street":"West"}]
    });
    let b = json!({
        "displayName":"Nadia","mobilePhone":"2","homeAddress":{"street":"West","city":""},
        "businessAddress":{"street":""},
        "morePhones":[{"type":"mobile","number":"1"},{"type":"pager","number":"3"}],
        "moreAddresses":[{"type":"home","street":"East"},{"type":"work","street":"East"}]
    });
    let merged = merge_records(&a, &b);
    assert_eq!(merged["mobilePhone"], "1");
    assert_eq!(
        merged["morePhones"],
        json!([{"type":"mobile","number":"2"},{"type":"pager","number":"3"}])
    );
    assert_eq!(merged["homeAddress"], json!({"street":"East"}));
    assert_eq!(
        merged["moreAddresses"],
        json!([{"type":"home","street":"West"},{"type":"work","street":"East"}])
    );
    assert!(merged["personalNotes"].is_null(), "{merged}");
}

#[test]
fn microsoft_gets_what_it_has_no_field_for_as_readable_notes() {
    let (url, log) = http(|r| match r.method.as_str() {
        "PATCH" => {
            let mut saved: Value = serde_json::from_str(&r.body).unwrap();
            saved["id"] = json!("1");
            (200, saved.to_string())
        }
        "DELETE" => (204, String::new()),
        _ => (404, String::new()),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("work",&json!({"id":"work","provider":"outlook","homeId":"alice.tenant","email":"a@example.test","oauth":{"accessToken":"fixture","expiresAt":chrono::Utc::now().timestamp()+3600},"testEnv":{"graph":format!("{url}/v1.0"),"authority":url}})).unwrap();
    for contact in [
        json!({"id":"1","displayName":"Nadia","emailAddresses":[{"address":"n@example.test"}],
            "mobilePhone":"123","homeAddress":{"street":"East"},"personalNotes":""}),
        json!({"id":"2","displayName":"Nadia","emailAddresses":[{"address":"n@example.test"}],
            "mobilePhone":"456","homeAddress":{"street":"West","city":"Giza"},"personalNotes":"Second"}),
    ] {
        s.save_item("work", "people", contact).unwrap();
    }
    let record = |id: &str| s.record("work", "people", id).unwrap();
    let (primary, source) = (record("1"), record("2"));
    let mut contact = merge_records(&primary, &source);
    assert_eq!(contact["morePhones"][0]["number"], "456");
    contact["birthdayText"] = json!("--05-17");
    // What the user cleared must reach Microsoft as it is.
    contact["jobTitle"] = json!("");
    contact["birthday"] = Value::Null;
    contact["homePhones"] = json!([]);
    let body = json!({"id":"1","contact":contact,"mergePrimary":primary,"mergeSource":source});
    let request = json!({"op":"item","kind":"people","body":body});
    jobs::execute(&s, "work", request).unwrap();

    let log = log.lock().unwrap();
    let patch = log.iter().find(|r| r.method == "PATCH").unwrap();
    let sent: Value = serde_json::from_str(&patch.body).unwrap();
    for key in ["morePhones", "moreAddresses", "birthdayText"] {
        assert!(sent.get(key).is_none(), "{key} in {sent}");
    }
    assert_eq!(
        sent["personalNotes"],
        "Second\nMobile Phone: 456\nWest, Giza\n--05-17"
    );
    assert_eq!(sent["mobilePhone"], "123");
    assert_eq!(sent["homeAddress"], json!({"street":"East"}));
    assert_eq!(sent["jobTitle"], "");
    assert_eq!(sent["homePhones"], json!([]));
    assert_eq!(sent.get("birthday"), Some(&Value::Null));
    assert!(log.iter().any(|r| r.method == "DELETE"));
}

/// An empty card of one version, and the same with one more line.
fn card_with(version: &str, line: &str) -> (String, String) {
    let empty = format!("BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Nadia\r\nEND:VCARD\r\n");
    let given = empty.replace("END:", &format!("{line}\r\nEND:"));
    (empty, given)
}

#[test]
fn a_birthday_marked_as_text_stays_text_even_when_it_reads_as_a_date() {
    for text in ["1990-05-17", " 1990-05-17 ", "19900517", "--0517"] {
        let lines = [
            ("4.0", format!("BDAY;VALUE=text:{text}")),
            ("3.0", format!("X-BAREED-BDAY-TEXT:{text}")),
        ];
        for (version, line) in &lines {
            let (_, given) = card_with(version, line);
            let contact = cards(&given).unwrap().remove(0);
            assert_eq!(contact.birthday, text);
            assert!(contact.birthday_text, "{line}");
            let item = contact.item();
            assert_eq!(item["birthdayText"], text);
            assert!(item["birthday"].is_null(), "{item}");
            let back = Contact::from_item(&item);
            assert_eq!(back, contact);
            assert_eq!(birthday_lines(&card(&back, &given)), [line.as_str()]);
            for (version, line) in &lines {
                let (empty, _) = card_with(version, "");
                assert_eq!(birthday_lines(&card(&back, &empty)), [line.as_str()]);
            }
            let microsoft = back.for_microsoft();
            assert_eq!(
                (microsoft.birthday.as_str(), microsoft.birthday_text),
                ("", false)
            );
            assert_eq!(microsoft.notes, text);
        }
    }
    let (_, blank) = card_with("4.0", "BDAY;VALUE=text:  ");
    let contact = cards(&blank).unwrap().remove(0);
    assert_eq!(
        (contact.birthday.as_str(), contact.birthday_text),
        ("", false)
    );
}

#[test]
fn a_birthday_can_change_between_text_and_a_date_that_reads_the_same() {
    for (version, text, date) in [
        ("4.0", "BDAY;VALUE=text:1990-05-17", "BDAY:19900517"),
        ("3.0", "X-BAREED-BDAY-TEXT:1990-05-17", "BDAY:1990-05-17"),
    ] {
        for (from, to, want) in [
            (text, date, json!({"birthday":"1990-05-17T00:00:00Z"})),
            (date, text, json!({"birthdayText":"1990-05-17"})),
            (
                date,
                text,
                json!({"birthday":null,"birthdayText":"1990-05-17"}),
            ),
        ] {
            let (_, old) = card_with(version, from);
            let seen = cards(&old).unwrap()[0].item();
            let new = updated_card(&old, &seen, &want).unwrap();
            assert_eq!(birthday_lines(&new), [to], "{version}: {want}");
        }
    }
}

#[test]
fn a_birthday_that_is_a_date_stays_one_and_other_edits_leave_its_line() {
    for (line, birthday) in [("BDAY:19900517", "1990-05-17"), ("BDAY:--0517", "--05-17")] {
        let (empty, given) = card_with("4.0", line);
        let contact = cards(&given).unwrap().remove(0);
        assert_eq!(contact.birthday, birthday);
        assert!(!contact.birthday_text, "{line}");
        let back = Contact::from_item(&contact.item());
        assert_eq!(back, contact);
        assert_eq!(birthday_lines(&card(&back, &empty)), [line]);
    }
    for line in [
        "BDAY:19900517",
        "BDAY:--0517",
        "BDAY;VALUE=text:1990-05-17",
        "BDAY;VALUE=text:--05-17",
        "BDAY;VALUE=text: spring ",
    ] {
        let (_, old) = card_with("4.0", line);
        let seen = cards(&old).unwrap()[0].item();
        let new = updated_card(&old, &seen, &json!({"jobTitle":"Lead"})).unwrap();
        assert_eq!(birthday_lines(&new), [line]);
        assert!(new.contains("TITLE:Lead"));
    }
}

#[test]
fn a_birthday_without_a_year_marked_as_text_stays_text() {
    let lines = [
        ("4.0", "BDAY;VALUE=text:--05-17"),
        ("3.0", "X-BAREED-BDAY-TEXT:--05-17"),
    ];
    for (version, line) in lines {
        let (_, given) = card_with(version, line);
        let contact = cards(&given).unwrap().remove(0);
        assert_eq!(contact.birthday, "--05-17");
        assert!(contact.birthday_text, "{line}");
        let item = contact.item();
        assert_eq!(item["birthdayText"], "--05-17");
        assert_eq!(item["birthdayIsText"], true);
        assert!(item["birthday"].is_null());
        let back = Contact::from_item(&item);
        assert_eq!(back, contact);
        for (version, line) in lines {
            let (empty, _) = card_with(version, "");
            assert_eq!(birthday_lines(&card(&back, &empty)), [line]);
        }
        // Another edit leaves the line alone.
        let new = updated_card(&given, &item, &json!({"jobTitle":"Lead"})).unwrap();
        assert_eq!(birthday_lines(&new), [line]);
        // A date replaces it, with or without a year.
        for (want, v3, v4) in [
            (
                json!({"birthday":"1990-05-17T00:00:00Z"}),
                "BDAY:1990-05-17",
                "BDAY:19900517",
            ),
            (
                json!({"birthdayText":"--05-17"}),
                "BDAY;X-APPLE-OMIT-YEAR=1604:1604-05-17",
                "BDAY:--0517",
            ),
        ] {
            let new = updated_card(&given, &item, &want).unwrap();
            let date = if version == "3.0" { v3 } else { v4 };
            assert_eq!(birthday_lines(&new), [date], "{want}");
        }
        let mut body = item.clone();
        fold_for_microsoft(&mut body);
        assert_eq!(body["personalNotes"], "--05-17");
        for key in ["birthdayText", "birthdayIsText"] {
            assert!(body.get(key).is_none(), "{key} in {body}");
        }
    }
    // Only the text that reads as such a date needs the mark.
    for text in ["1990-05-17", "--0517", "spring"] {
        let (_, given) = card_with("4.0", &format!("BDAY;VALUE=text:{text}"));
        let item = cards(&given).unwrap()[0].item();
        assert!(item.get("birthdayIsText").is_none(), "{item}");
    }
    let (_, date) = card_with("4.0", "BDAY:--0517");
    let item = cards(&date).unwrap()[0].item();
    assert!(item.get("birthdayIsText").is_none(), "{item}");
}

#[test]
fn a_merge_keeps_whether_a_birthday_is_text() {
    let named = |more: Value| {
        let mut record = json!({"displayName":"Nadia","mobilePhone":"1"});
        let fields = record.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        record
    };
    let none = named(json!({}));
    let text = named(json!({"birthdayText":"--05-17","birthdayIsText":true}));
    let yearless = named(json!({"birthdayText":"--05-17"}));
    let date = named(json!({"birthday":"1990-05-17T00:00:00Z"}));
    for (primary, other, marked) in [
        (&text, &none, true),
        (&none, &text, true),
        (&text, &yearless, true),
        (&yearless, &text, false),
        (&yearless, &none, false),
        (&text, &Value::Null, true),
    ] {
        let merged = merge_records(primary, other);
        assert_eq!(merged["birthdayText"], "--05-17");
        let mark = merged.get("birthdayIsText");
        assert_eq!(mark, marked.then_some(&json!(true)), "{merged}");
        assert!(merged["personalNotes"].is_null(), "{merged}");
    }
    for (primary, other) in [(&text, &date), (&date, &text)] {
        let merged = merge_records(primary, other);
        assert_eq!(merged["birthday"], "1990-05-17T00:00:00Z");
        assert_eq!(merged["personalNotes"], "--05-17");
        for key in ["birthdayText", "birthdayIsText"] {
            assert!(merged.get(key).is_none(), "{key} in {merged}");
        }
    }
}

#[test]
fn a_birthday_kept_as_text_is_not_kept_as_a_date() {
    let contact = |birthday: &str, birthday_text: bool| Contact {
        name: "Nadia".into(),
        birthday: birthday.into(),
        birthday_text,
        ..Contact::default()
    };
    for birthday in ["1990-05-17", "--05-17"] {
        let (text, date) = (contact(birthday, true), contact(birthday, false));
        assert!(!text.kept_in(&date), "{birthday}");
        assert!(!date.kept_in(&text), "{birthday}");
        assert!(text.kept_in(&text) && date.kept_in(&date), "{birthday}");
        assert!(contact("", false).kept_in(&text), "{birthday}");
    }
}

#[test]
fn a_server_that_makes_a_text_birthday_a_date_never_loses_the_duplicate() {
    for (text, written, date) in [
        (
            "1990-05-17",
            "X-BAREED-BDAY-TEXT:1990-05-17",
            "BDAY:1990-05-17",
        ),
        (
            "--05-17",
            "X-BAREED-BDAY-TEXT:--05-17",
            "BDAY;X-APPLE-OMIT-YEAR=1604:1604-05-17",
        ),
    ] {
        let line = format!("BDAY;VALUE=text:{text}");
        let second = RICH_B.replace("BDAY:1990-05-17", &line);
        let f = Fixture::with(RICH_A, &second);
        f.merge().unwrap();
        f.refresh();
        let saved = Contact::from_item(&f.record(FIRST).unwrap());
        assert_eq!((saved.birthday.as_str(), saved.birthday_text), (text, true));

        let f = Fixture::with(RICH_A, &second);
        f.book.lock().unwrap().rewrites = vec![(written, date)];
        assert!(f.merge().is_err(), "{text}");
        assert_eq!(f.methods(), ["PUT", "GET"], "{text}");
        f.assert_kept(text);
    }
}
