//! The calendars of other people an account shows beside its own.
use super::*;
use std::collections::HashSet;

/// Which calendars of an account may not be seen now.
pub struct OutOfView {
    /// The calendars of other people that are in the list and may be seen.
    open: HashSet<String>,
    lost: HashSet<String>,
}
impl OutOfView {
    /// Whether an event is in such a calendar: one whose owner took the access
    /// back, or someone else's that is not, or no longer, in the list. Its
    /// events may still be here while a change to one waits to be sent.
    pub fn hides(&self, event: &Value) -> bool {
        let calendar = val(event, "/calendarId");
        self.lost.contains(&calendar)
            || crate::calendar::shared::is_shared(&calendar) && !self.open.contains(&calendar)
    }
}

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
    /// What tells the events that are neither shown nor reminded of, whatever
    /// of them is still here.
    pub fn out_of_view(&self, account: &str) -> Result<OutOfView> {
        let lost = self.lost_calendars(account)?;
        let listed = self.calendars(account)?;
        let listed: HashSet<String> = listed.iter().map(|c| val(c, "/id")).collect();
        // Added by the user, and still listed: a refresh that was under way
        // while one was removed can put it in the list once more.
        let added = self.mounted_calendars(account)?;
        let open = added
            .iter()
            .map(|c| val(c, "/id"))
            .filter(|id| listed.contains(id) && !lost.contains(id))
            .collect();
        Ok(OutOfView { open, lost })
    }
    /// The calendars whose owner took the access back.
    pub fn lost_calendars(&self, account: &str) -> Result<HashSet<String>> {
        let list = self.calendars(account)?;
        let lost = list.iter().filter(|c| c["accessLost"] == true);
        Ok(lost.map(|c| val(c, "/id")).collect())
    }
    /// Changes the saved events of a calendar at once: what its owner no
    /// longer lets this account see goes whatever else a refresh reads, and
    /// whatever the user edited meanwhile. `change` gives none for an event
    /// that goes and leaves an event as it is to keep it. Answers how many
    /// it changed.
    fn withdraw(
        &self,
        account: &str,
        calendar: &str,
        change: impl Fn(&Tx, &str, &Value) -> Result<Option<Value>>,
    ) -> Result<usize> {
        let mut changed = 0;
        for row in self.rows(key(&["record", account, "calendar"])) {
            let v = self.unpack(&row?.1)?;
            if val(&v, "/calendarId") != calendar {
                continue;
            }
            let id = val(&v, "/id");
            let k = Self::record_key(account, "calendar", &id);
            changed += self.retrying(|| {
                let tx = self.tx();
                let Some(now) = tx.get_for_update(&k, true)? else {
                    return Ok(0);
                };
                let now = self.unpack(&now)?;
                match change(&tx, &id, &now)? {
                    Some(new) if new == now => return Ok(0),
                    Some(new) => tx.put(&k, self.pack(&new))?,
                    None => tx.delete(&k)?,
                }
                self.commit(tx)?;
                Ok(1)
            })?;
        }
        if changed > 0 {
            self.changed("calendar");
        }
        Ok(changed)
    }
    /// Takes away every saved event of a calendar, except one with a change
    /// of the user's that still waits to be sent.
    pub fn forget_calendar_events(&self, account: &str, calendar: &str) -> Result<usize> {
        self.withdraw(account, calendar, |tx, id, now| {
            let waits = self.org_protected_tx(tx, account, "calendar", id)?;
            Ok(waits.then(|| now.clone()))
        })
    }
    /// Leaves of the saved private events of a calendar only when they are.
    pub fn conceal_private_events(&self, account: &str, calendar: &str) -> Result<usize> {
        self.withdraw(account, calendar, |_, _, now| {
            let mut now = now.clone();
            crate::calendar::shared::conceal(&mut now);
            Ok(Some(now))
        })
    }
}
