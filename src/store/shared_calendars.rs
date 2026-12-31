//! The calendars of other people an account shows beside its own.
use super::*;

impl Store {
    /// Each as `{id, name, color}`; the name and the colour are the user's
    /// own for it, empty while they keep the owner's.
    pub fn mounted_calendars(&self, account: &str) -> Result<Vec<Value>> {
        Ok(
            match self.db.get(key(&["calendars", account, "mounted"]))? {
                Some(data) => self.unpack(&data)?.as_array().cloned().unwrap_or_default(),
                None => vec![],
            },
        )
    }
    fn change_mounted(
        &self,
        account: &str,
        change: impl Fn(&mut Vec<Value>) -> Result<()>,
    ) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let k = key(&["calendars", account, "mounted"]);
            let mut list = match tx.get_for_update(&k, true)? {
                Some(data) => self.unpack(&data)?.as_array().cloned().unwrap_or_default(),
                None => vec![],
            };
            change(&mut list)?;
            tx.put(&k, self.pack(&json!(list)))?;
            self.commit(tx)
        })?;
        self.calendar.bump();
        Ok(())
    }
    /// Adds a calendar. One already there stays as it is: `false`.
    pub fn mount_calendar(&self, account: &str, id: &str) -> Result<bool> {
        let there = |list: &[Value]| list.iter().any(|c| c["id"] == id);
        let new = !there(&self.mounted_calendars(account)?);
        self.change_mounted(account, |list| {
            if !there(list) {
                list.push(json!({"id":id,"name":"","color":""}));
            }
            Ok(())
        })?;
        Ok(new)
    }
    /// Changes the name or the colour it has on this computer.
    pub fn change_mounted_calendar(&self, account: &str, id: &str, to: &Value) -> Result<()> {
        self.change_mounted(account, |list| {
            let mount = list
                .iter_mut()
                .find(|c| c["id"] == id)
                .ok_or(crate::i18n::tr("That calendar is no longer available."))?;
            for field in ["name", "color"] {
                if to[field].is_string() {
                    mount[field] = to[field].clone();
                }
            }
            Ok(())
        })
    }
    pub fn unmount_calendar(&self, account: &str, id: &str) -> Result<()> {
        self.change_mounted(account, |list| {
            list.retain(|c| c["id"] != id);
            Ok(())
        })?;
        // Out of the list its events are pruned with the next refresh.
        let left: Vec<Value> = self
            .calendars(account)?
            .into_iter()
            .filter(|c| c["id"] != id)
            .collect();
        self.set_calendars(account, &json!(left))
    }
}
