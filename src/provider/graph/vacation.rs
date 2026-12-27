use super::{quote, Graph};
use crate::{autoreply, i18n::tr, store::val, Result};
use serde_json::{json, Value};

fn action(event: &Value, options: &Value) -> Option<&'static str> {
    if event["isCancelled"] != false || event["type"] == "seriesMaster" {
        return None;
    }
    if event["isOrganizer"] == true
        && options["cancel"] == true
        && event["attendees"].as_array().is_some_and(|a| !a.is_empty())
    {
        return Some("cancel");
    }
    if event["isOrganizer"] == false
        && options["decline"] == true
        && matches!(
            event["responseStatus"]["response"].as_str(),
            Some("notResponded" | "tentativelyAccepted" | "accepted" | "none")
        )
    {
        return Some("decline");
    }
    None
}

impl Graph {
    pub(crate) fn vacation_plan(&self, change: &Value) -> Result<Vec<Value>> {
        let (start, end) = autoreply::interval(change)?;
        let options = &change["calendar"];
        let mut plan = Vec::new();
        if options["decline"] == true || options["cancel"] == true {
            self.pages("/me/calendarView", &[
                ("startDateTime", &start.to_rfc3339()), ("endDateTime", &end.to_rfc3339()),
                ("$select","id,changeKey,type,subject,start,end,isCancelled,isOrganizer,attendees,responseStatus")
            ], |event| {
                if let Some(kind) = action(&event, options) {
                    let id = val(&event,"/id");
                    let from = autoreply::pair_instant(&event["start"]);
                    let until = autoreply::pair_instant(&event["end"]);
                    let (Some(from),Some(until)) = (from,until) else {
                        return Err(tr("Could not preview calendar changes.").into());
                    };
                    if id.is_empty() {
                        return Err(tr("Could not preview calendar changes.").into());
                    }
                    if from < end && until > start {
                        plan.push(json!({"id":id,"action":kind,"version":event["changeKey"],
                            "subject":event["subject"],"start":from.format("%Y-%m-%d %H:%M UTC").to_string()}));
                    }
                }
                Ok(())
            })?;
        }
        plan.sort_by_cached_key(|e| (val(e, "/start"), val(e, "/id")));
        plan.dedup_by(|a, b| a["id"] == b["id"]);
        tracing::debug!(event = "vacation.preview", count = plan.len());
        Ok(plan)
    }

    pub(crate) fn apply_vacation(&self, change: &Value, plan: &[Value]) -> Result<Value> {
        if change["preview"].as_array().map(Vec::as_slice) != Some(plan) {
            return Err(tr("Your calendar changed. Preview the absence again.").into());
        }
        let setting = self.set_auto_replies(change)?;
        // Notifications cannot be unsent. Never replay a partially completed batch.
        let partial = || {
            tracing::warn!(event = "vacation.partial");
            let mut saved = setting.clone();
            saved["calendarIncomplete"] = json!(true);
            Ok(saved)
        };
        if change["calendar"]["block"] == true {
            let event = json!({"subject":tr("Out of office"),"showAs":"oof","isReminderOn":false,
                "start":change["scheduledStartDateTime"],"end":change["scheduledEndDateTime"]});
            if self.req("POST", "/me/events", &[], Some(&event)).is_err() {
                return partial();
            }
        }
        for item in plan {
            let path = format!(
                "/me/events/{}/{}",
                quote(&val(item, "/id")),
                val(item, "/action")
            );
            let body = if item["action"] == "decline" {
                json!({"sendResponse":true})
            } else {
                json!({"comment":""})
            };
            if self.req("POST", &path, &[], Some(&body)).is_err() {
                return partial();
            }
        }
        tracing::info!(
            event = "vacation.applied",
            count = plan.len(),
            block = change["calendar"]["block"] == true
        );
        Ok(setting)
    }
}

#[test]
fn only_selected_meetings_and_invitations_are_changed() {
    let mut event = json!({"isCancelled":false,"isOrganizer":true,"attendees":[]});
    let both = json!({"cancel":true,"decline":true});
    assert_eq!(action(&event, &both), None);
    event["attendees"] = json!([{}]);
    assert_eq!(action(&event, &both), Some("cancel"));
    assert_eq!(action(&event, &json!({"decline":true})), None);
    event["isOrganizer"] = json!(false);
    event["responseStatus"] = json!({"response":"notResponded"});
    assert_eq!(action(&event, &both), Some("decline"));
    assert_eq!(action(&event, &json!({"cancel":true})), None);
    event["isCancelled"] = json!(true);
    assert_eq!(action(&event, &both), None);
}
