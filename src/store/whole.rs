//! Which folders are downloaded whole. Until then, a search of one of them
//! may miss mail that is still only on the server.
use super::*;

const FAMILY: &str = "folder-whole";
/// Proton's messages are read as one list, whatever folder they are in.
const PROTON: &str = "proton";

impl Store {
    /// The folders of a mailbox not downloaded whole yet.
    pub fn unfinished_folders(&self, account: &str) -> Result<Vec<String>> {
        let config = self.config(account)?;
        let provider = val(&config, "/provider");
        if !matches!(provider.as_str(), "outlook" | "imap" | "proton" | "proton-native") {
            return Ok(vec![]);
        }
        let noted = |id: &str| -> Result<bool> { Ok(self.db.get(key(&[FAMILY, account, id]))?.is_some()) };
        if provider == "proton-native" && noted(PROTON)? {
            return Ok(vec![]);
        }
        let mut left = vec![];
        for f in config["folders"].as_array().into_iter().flatten() {
            let id = val(f, "/id");
            // Labels list mail that is in another folder.
            let real = !id.is_empty() && !id.starts_with('@') && f["virtual"] != true && f["synthetic"] != true && f["role"] != "label";
            if real && !noted(&id)? {
                left.push(id);
            }
        }
        if left.is_empty() {
            return Ok(left);
        }
        // Mail downloaded by an earlier version has other signs of it.
        let cursors = self.cursors_with_scan_gens(account)?.0;
        if provider == "proton-native" {
            return Ok(if cursors[PROTON].is_string() { vec![] } else { left });
        }
        let mut out = vec![];
        for id in left {
            let finished = (provider == "outlook" && cursors[&id].is_string())
                || cursors[&id]["scan"]["exists"].is_u64()
                || self.db.get(key(&["folder-coverage", account, &id]))?.is_some();
            if !finished {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// Notes that a folder is downloaded whole. It stays so while a later
    /// sync goes through the folder again.
    pub fn note_whole_folder(&self, account: &str, folder: &str) -> Result<()> {
        Ok(self.db.put(key(&[FAMILY, account, folder]), b"")?)
    }

    /// A mailbox downloaded whole, for the tests.
    #[cfg(test)]
    pub fn note_all_whole(&self, account: &str) {
        for f in self.config(account).unwrap()["folders"].as_array().into_iter().flatten() {
            self.note_whole_folder(account, &val(f, "/id")).unwrap();
        }
    }
    /// A folder still being downloaded, for the tests.
    #[cfg(test)]
    pub fn note_unfinished(&self, account: &str, folder: &str) {
        self.db.delete(key(&[FAMILY, account, folder])).unwrap();
    }

    /// Notes the folders an earlier version downloaded whole, before a sync
    /// takes the other signs of it away.
    pub fn note_whole_folders(&self, account: &str) -> Result<()> {
        let config = self.config(account)?;
        let left = self.unfinished_folders(account)?;
        if config["provider"] == "proton-native" {
            return if left.is_empty() { self.note_whole_folder(account, PROTON) } else { Ok(()) };
        }
        for f in config["folders"].as_array().into_iter().flatten() {
            let id = val(f, "/id");
            let known = id.is_empty() || f["synthetic"] == true || left.contains(&id);
            if !known && self.db.get(key(&[FAMILY, account, &id]))?.is_none() {
                self.note_whole_folder(account, &id)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(provider: &str) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let folders = json!([
            {"id":"INBOX","name":"Inbox","role":"inbox"},
            {"id":"Archive","name":"Archive","role":"archive"},
            {"id":"Labels/Work","name":"Work","role":"label"},
            {"id":"Junk","name":"Junk","role":"junk","synthetic":true}
        ]);
        s.save_config("a", &json!({"id":"a","email":"a@x.test","provider":provider,"folders":folders})).unwrap();
        (dir, s)
    }

    #[test]
    fn a_folder_counts_as_whole_once_its_download_ended() {
        let (_dir, s) = mailbox("imap");
        assert_eq!(s.unfinished_folders("a").unwrap(), ["INBOX", "Archive"]);
        s.note_whole_folder("a", "INBOX").unwrap();
        assert_eq!(s.unfinished_folders("a").unwrap(), ["Archive"]);
    }

    #[test]
    fn earlier_downloads_stay_whole_while_a_sync_goes_through_them_again() {
        let (_dir, s) = mailbox("imap");
        s.folder_coverage("a", "INBOX", &json!({"read":true})).unwrap();
        assert_eq!(s.unfinished_folders("a").unwrap(), ["Archive"]);
        s.note_whole_folders("a").unwrap();
        s.folder_coverage("a", "INBOX", &Value::Null).unwrap();
        assert_eq!(s.unfinished_folders("a").unwrap(), ["Archive"]);
    }

    #[test]
    fn microsoft_and_proton_tell_by_their_place_in_the_list() {
        let (_dir, s) = mailbox("outlook");
        s.set_cursor("a", "INBOX", &json!({"next":"https://x.test/page"})).unwrap();
        s.set_cursor("a", "Archive", &json!("https://x.test/delta")).unwrap();
        assert_eq!(s.unfinished_folders("a").unwrap(), ["INBOX"]);
        let (_dir, s) = mailbox("proton-native");
        assert_eq!(s.unfinished_folders("a").unwrap().len(), 2);
        s.set_cursor("a", "proton", &json!("event")).unwrap();
        assert!(s.unfinished_folders("a").unwrap().is_empty());
        let (_dir, s) = mailbox("sample");
        assert!(s.unfinished_folders("a").unwrap().is_empty());
    }
}
