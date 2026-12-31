//! Interactive Microsoft 365 operations. Delegated data never enters a personal
//! sync cursor, retry queue, sender alias list or cached calendar.
use super::*;
use crate::{calendar::availability::Window, i18n::tr, provider::delivery};
use chrono::Utc;

fn address(raw: &str) -> Result<String> {
    delivery::single(raw)
        .filter(|s| s == raw && !s.contains(['/', '\\']))
        .ok_or_else(|| tr("Enter one email address.").into())
}

fn segment(value: &Value, key: &str) -> Result<String> {
    let id = val(value, key);
    if matches!(id.as_str(), "" | "." | "..") {
        return Err(tr("Select a Microsoft resource.").into());
    }
    Ok(quote(&id))
}

pub(crate) fn outlook_link(link: &str) -> bool {
    url::Url::parse(link).is_ok_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && matches!(
                url.host_str(),
                Some("outlook.office.com" | "outlook.office365.com" | "outlook.live.com")
            )
            && matches!(url.path().split('/').nth(1), Some("mail" | "owa"))
    })
}

pub(super) fn reaction_available(config: &Value, msg: &Value) -> bool {
    crate::avatar::is_microsoft_work_account(config)
        && msg["isDraft"] == false
        && outlook_link(&val(msg, "/webLink"))
        && msg["internetMessageHeaders"]
            .as_array()
            .is_some_and(|headers| {
                !headers.iter().any(|h| {
                    val(h, "/name")
                        .trim()
                        .eq_ignore_ascii_case("x-ms-reactions")
                        && val(h, "/value").trim().eq_ignore_ascii_case("disallow")
                })
            })
}

impl Graph {
    pub(crate) fn exchange(&self, config: &Value, b: &Value) -> Result<Value> {
        let action = val(b, "/action");
        let work = crate::avatar::is_microsoft_work_account(config);
        let own = val(config, "/email");
        let delegated = || -> Result<String> {
            let owner = address(&val(b, "/owner"))?;
            let alias = config["providerAliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|s| owner.eq_ignore_ascii_case(s));
            if !work || alias || owner.eq_ignore_ascii_case(&own) {
                return Err(tr("Enter a different shared mailbox address.").into());
            }
            Ok(owner)
        };
        // A signed-in mailbox operation must never silently switch a delegated
        // resource back to /me, even if this token also grants personal access.
        if b.get("owner").is_some()
            && !matches!(
                action.as_str(),
                "mailbox" | "mount" | "read" | "send" | "calendar" | "addEvent"
            )
        {
            return Err(tr("Select a Microsoft resource.").into());
        }
        let mut items = Vec::new();
        let need = crate::provider::oauth::exchange_permission(
            if action == "schedule" && b["rooms"] == true {
                "rooms"
            } else {
                &action
            },
        );
        if let Some(scope) = need {
            if !work || !crate::provider::oauth::has_exchange_scope(config, scope) {
                return Err(tr("Enable the required Microsoft permissions and try again.").into());
            }
        }
        match action.as_str() {
            "calendars" => {
                self.pages(
                    "/me/calendars",
                    &[("$select", "id,name,owner,canShare")],
                    |c| {
                        if c["canShare"] == true
                            && val(&c, "/owner/address").eq_ignore_ascii_case(&own)
                            && !val(&c, "/id").is_empty()
                        {
                            items.push(json!({"id":c["id"],"name":c["name"]}));
                        }
                        Ok(())
                    },
                )?;
            }
            "share" => {
                let id = segment(b, "/calendar")?;
                let role = val(b, "/role");
                let guest = address(&val(b, "/recipient"))?;
                if !matches!(role.as_str(), "read" | "write") {
                    return Err(tr("Select a Microsoft resource.").into());
                }
                let path = format!("/me/calendars/{id}");
                let calendar = self.req("GET", &path, &[("$select", "owner,canShare")], None)?;
                if calendar["canShare"] != true
                    || !val(&calendar, "/owner/address").eq_ignore_ascii_case(&own)
                {
                    return Err(tr("Only the owner can share this calendar.").into());
                }
                self.req(
                    "POST",
                    &format!("{path}/calendarPermissions"),
                    &[],
                    Some(&json!({"emailAddress":{"address":guest},"role":role})),
                )?;
            }
            "calendar" | "addEvent" => {
                let owner = delegated()?;
                let path = format!("/users/{}/calendar", quote(&owner));
                let calendar = self.req("GET", &path, &[("$select", "id,name,canEdit")], None)?;
                if action == "addEvent" {
                    if calendar["canEdit"] != true {
                        return Err(tr("This calendar cannot be changed.").into());
                    }
                    if !b["transactionId"]
                        .as_str()
                        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
                    {
                        return Err(tr("Select a Microsoft resource.").into());
                    }
                    let mut event =
                        crate::calendar::editor::patch(&b["event"], &Value::Null, true)?;
                    event["transactionId"] = b["transactionId"].clone();
                    self.req("POST", &format!("{path}/events"), &[], Some(&event))?;
                } else {
                    let start = Utc::now();
                    let end = start + chrono::Duration::days(30);
                    let events = self.req(
                        "GET",
                        &format!("/users/{}/calendarView", quote(&owner)),
                        &[
                            ("startDateTime", &start.to_rfc3339()),
                            ("endDateTime", &end.to_rfc3339()),
                            ("$select", "subject,start,end"),
                            ("$orderby", "start/dateTime"),
                            ("$top", "50"),
                        ],
                        None,
                    )?;
                    return Ok(
                        json!({"action":action,"owner":owner,"edit":calendar["canEdit"]==true,"items":Self::items(&events)?}),
                    );
                }
            }
            "mount" => {
                let owner = delegated()?;
                self.probe_mailbox(&owner)?;
                return Ok(json!({"action":action,"owner":owner}));
            }
            "mailbox" | "read" => {
                let owner = delegated()?;
                let path = format!("/users/{}", quote(&owner));
                if action == "read" {
                    let id = segment(b, "/id")?;
                    let m = self.req(
                        "GET",
                        &format!("{path}/messages/{id}"),
                        &[("$select", "subject,from,body,webLink")],
                        None,
                    )?;
                    return Ok(json!({"action":action,"owner":owner,"item":m}));
                }
                let messages = self.req(
                    "GET",
                    &format!("{path}/mailFolders/inbox/messages"),
                    &[
                        ("$select", "id,subject,from,receivedDateTime"),
                        ("$orderby", "receivedDateTime desc"),
                        ("$top", "50"),
                    ],
                    None,
                )?;
                return Ok(json!({"action":action,"owner":owner,"items":Self::items(&messages)?}));
            }
            "send" => {
                let owner = delegated()?;
                if b["confirmed"] != true {
                    return Err(tr("Confirm delegated sending.").into());
                }
                // Only Exchange knows the current Send As / Send on Behalf
                // grants. Never substitute the signed-in sender after a refusal.
                let mut msg = Self::message(
                    &json!({"to":b["draft"]["to"],"subject":b["draft"]["subject"],"body":b["draft"]["body"]}),
                )?;
                msg["from"] = json!({"emailAddress":{"address":owner}});
                let payload = json!({"message":msg});
                Self::check_graph_payload_size(&b["draft"], &payload)?;
                let response = self.call("POST", "/me/sendMail", &[], Some(&payload))??;
                if response.status().as_u16() != 202 {
                    Self::read(response)?;
                    return Err(tr("Sending was not confirmed. Check Sent Items and your delegated rights before retrying.").into());
                }
            }
            "groups" => {
                self.pages(
                    "/me/memberOf/microsoft.graph.group",
                    &[
                        ("$select", "displayName,mail,groupTypes"),
                        ("$count", "true"),
                    ],
                    |g| {
                        if g["groupTypes"]
                            .as_array()
                            .is_some_and(|types| types.iter().any(|t| t == "Unified"))
                        {
                            if let Ok(mail) = address(&val(&g, "/mail")) {
                                items.push(json!({"name":g["displayName"],"address":mail}));
                            }
                        }
                        Ok(())
                    },
                )?;
            }
            "message" => {
                let id = segment(b, "/remote")?;
                let expand = format!(
                    "singleValueExtendedProperties($filter=id eq '{}' or id eq '{}')",
                    votes::OPTIONS,
                    votes::RESPONSE
                );
                let msg = self.req(
                    "GET",
                    &format!("/me/messages/{id}"),
                    &[
                        ("$select", "webLink,isDraft,internetMessageHeaders"),
                        ("$expand", &expand),
                    ],
                    None,
                )?;
                return Ok(
                    json!({"action":action,"link":msg["webLink"],"reactions":reaction_available(config,&msg),
                    "choices":votes::choices(&msg),"response":votes::response(&msg)}),
                );
            }
            "votes" => {
                return Ok(json!({"action":action,"tally":self.vote_tally(&val(b, "/remote"))?}))
            }
            "recall" => return self.recall_link(config, &val(b, "/remote"), &val(b, "/messageId")),
            "schedule" if work => return self.schedule_options(b, &own),
            _ => return Err(tr("Select a Microsoft resource.").into()),
        }
        Ok(json!({"action":action,"items":items}))
    }

    fn schedules(&self, window: Window, people: &[String]) -> Result<Vec<Value>> {
        let mut results = Vec::new();
        for batch in people.chunks(20) {
            let page = self.req(
                "POST",
                "/me/calendar/getSchedule",
                &[],
                Some(&window.query(batch)),
            )?;
            for item in Self::items(&page)? {
                // Do not send private calendar details to the desktop.
                results.push(json!({"scheduleId":item["scheduleId"],"availabilityView":item["availabilityView"],"error":item["error"]}));
            }
        }
        Ok(results)
    }

    fn schedule_options(&self, b: &Value, own: &str) -> Result<Value> {
        let w = Window::parse(b)?;
        let mut people = Vec::new();
        for raw in b["people"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .chain([own])
        {
            let person = address(raw)?;
            if !people
                .iter()
                .any(|s: &String| s.eq_ignore_ascii_case(&person))
            {
                people.push(person)
            }
        }
        let mut rooms = Vec::new();
        let mut all = people.clone();
        if b["rooms"] == true {
            let building = val(b, "/building").trim().to_lowercase();
            let capacity = b["capacity"].as_u64().unwrap_or(0);
            self.pages(
                "/places/microsoft.graph.room",
                &[("$select", "displayName,emailAddress,building,capacity")],
                |room| {
                    let Ok(mail) = address(&val(&room, "/emailAddress")) else {
                        return Ok(());
                    };
                    if (building.is_empty()
                        || val(&room, "/building").trim().to_lowercase() == building)
                        && room["capacity"].as_u64().unwrap_or_default() >= capacity
                        && !all.iter().any(|s| s.eq_ignore_ascii_case(&mail))
                        && rooms.len() < 100
                    {
                        rooms.push(json!({
                            "address": mail, "name": room["displayName"],
                            "building": room["building"], "capacity": room["capacity"]
                        }));
                        all.push(mail);
                    }
                    Ok(())
                },
            )?;
        }
        let results = self.schedules(
            Window {
                start: w.start,
                end: w.shifted(8).end,
            },
            &all,
        )?;
        let slots: Vec<_> = (0..=8)
            .map(|i| {
                let slot = w.shifted(i);
                let states: Vec<_> = all.iter().map(|a| w.state(&results, a, i)).collect();
                json!({"start":slot.start,"end":slot.end,"states":states})
            })
            .collect();
        tracing::info!(
            attendees = people.len(),
            rooms = rooms.len(),
            "Compared meeting availability"
        );
        Ok(json!({"action":"schedule","people":people,"rooms":rooms,"slots":slots}))
    }

    pub(super) fn check_room(&self, check: &Value) -> Result<()> {
        let w = Window::parse(check)?;
        let room = address(&val(check, "/address"))?;
        let results = self.schedules(w, std::slice::from_ref(&room))?;
        if w.state(&results, &room, 0) != "free" {
            tracing::warn!("Room check failed before calendar write");
            return Err(tr("The room is busy or unavailable. Find times again.").into());
        }
        Ok(())
    }
}
