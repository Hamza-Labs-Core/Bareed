use super::*;
use unicode_casefold::UnicodeCaseFold;

impl Store {
    // Lists contain delivery addresses, not trusted identities. Keep them out of
    // the contact index and out of Graph's replace-on-sync collection.
    pub fn contact_lists(&self, account: &str) -> Result<Vec<Value>> {
        let mut lists = Vec::new();
        for hit in self.rows(key(&["record", account, "contact-lists"])) {
            lists.push(self.unpack(&hit?.1)?);
        }
        lists.sort_by_key(|v| val(v, "/displayName").to_lowercase());
        Ok(lists)
    }

    pub fn listed_contact(&self, account: &str, address: &str) -> Result<Option<Value>> {
        Ok(self
            .contact_for_email(account, address)?
            .map(|(mut v, own)| {
                if !own {
                    v["id"] = json!(Self::entry_id(
                        crate::calendar::LOCAL,
                        account,
                        val(&v, "/id")
                    ));
                }
                v
            }))
    }

    pub fn possible_duplicates(&self, account: &str, contact: &Value) -> Result<Vec<Value>> {
        let id = val(contact, "/id");
        let own = crate::store::local::own_id(&id);
        let account = if own.is_some() {
            crate::calendar::LOCAL
        } else {
            account
        };
        let id = own.unwrap_or(&id);
        let name = val(contact, "/displayName").trim().to_lowercase();
        // Older versions cached one address of a card that may have more.
        let emails_of = |v: &Value| Self::contact_emails(&crate::contacts::hydrated(v));
        let emails = emails_of(contact);
        let mut matches = vec![];
        for hit in self.rows(key(&["record", account, "people"])) {
            let other = self.unpack(&hit?.1)?;
            if other["id"] != id
                && ((!name.is_empty() && name == val(&other, "/displayName").trim().to_lowercase())
                    || !emails.is_disjoint(&emails_of(&other)))
            {
                matches.push(other);
            }
        }
        Ok(matches)
    }

    pub fn recent_from(&self, account: &str, address: &str) -> Result<Vec<(String, String)>> {
        let folded: String = address.trim().case_fold().collect();
        let tag = self.sender_tag(&folded, false);
        let mut mail = vec![];
        for hit in self.rows(key(&["from", account, &tag])) {
            let (_, brief_key) = hit?;
            if let Some(raw) = self.db.get(&brief_key)? {
                let brief = self.unpack(&raw)?;
                mail.push((val(&brief, "/date"), val(&brief, "/title")));
            }
        }
        mail.sort_unstable_by(|a, b| b.cmp(a));
        mail.truncate(5);
        Ok(mail)
    }
}
