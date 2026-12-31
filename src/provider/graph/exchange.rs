//! Interactive Microsoft 365 operations. Delegated data never enters a personal
//! sync cursor, retry queue, sender alias list or cached calendar.
use super::*;
use crate::{
    calendar::{
        horizon::{self, Answer, Search},
        shared,
    },
    i18n::tr,
    provider::delivery,
};

/// The rooms compared at once, and the pages read to find them.
const MAX_ROOMS: usize = 200;
const MAX_ROOM_PAGES: usize = 50;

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
                "mailbox" | "mount" | "read" | "send" | "calendar"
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
            "calendar" => {
                let owner = delegated()?;
                let calendar = self.shared_calendar(&owner)?;
                let write = crate::provider::oauth::has_exchange_scope(
                    config,
                    "Calendars.ReadWrite.Shared",
                );
                return Ok(json!({"action":action,"owner":owner,
                    "edit":calendar["canEdit"]==true && write,
                    "calendar":{"id":calendar["id"],"name":calendar["name"]}}));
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

    fn schedules(&self, search: &Search, people: &[String]) -> Result<Vec<Answer>> {
        let mut answers = Vec::new();
        for span in search.spans() {
            let mut results = Vec::new();
            for batch in people.chunks(20) {
                let page = self.req(
                    "POST",
                    "/me/calendar/getSchedule",
                    &[],
                    Some(&span.query(batch)),
                )?;
                for item in Self::items(&page)? {
                    // Do not send private calendar details to the desktop.
                    results.push(json!({"scheduleId":item["scheduleId"],"availabilityView":item["availabilityView"],"error":item["error"]}));
                }
            }
            answers.push(Answer { span, results });
        }
        Ok(answers)
    }

    fn schedule_options(&self, b: &Value, own: &str) -> Result<Value> {
        let started = std::time::Instant::now();
        let search = Search::parse(b)?;
        // A meeting in someone else's calendar is theirs: it is their time
        // that has to be free.
        let calendar = val(b, "/calendar");
        let own = shared::parts(&calendar).map_or(own, |(owner, _)| owner);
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
        let mut more_rooms = false;
        let mut all = people.clone();
        if b["rooms"] == true {
            let building = val(b, "/building").trim().to_lowercase();
            let capacity = b["capacity"].as_u64().unwrap_or(0);
            let (_, unread) = self.some_pages(
                "/places/microsoft.graph.room",
                &[
                    ("$select", "displayName,emailAddress,building,capacity"),
                    ("$top", "100"),
                ],
                MAX_ROOM_PAGES,
                |room| {
                    let Ok(mail) = address(&val(room, "/emailAddress")) else {
                        return true;
                    };
                    if (building.is_empty()
                        || val(room, "/building").to_lowercase().contains(&building))
                        && room["capacity"].as_u64().unwrap_or_default() >= capacity
                        && !all.iter().any(|s| s.eq_ignore_ascii_case(&mail))
                    {
                        if rooms.len() == MAX_ROOMS {
                            more_rooms = true;
                            return false;
                        }
                        rooms.push(json!({
                            "address": mail, "name": room["displayName"],
                            "building": room["building"], "capacity": room["capacity"]
                        }));
                        all.push(mail);
                    }
                    true
                },
            )?;
            more_rooms |= unread;
        }
        let answers = self.schedules(&search, &all)?;
        let slots: Vec<_> = search
            .candidates
            .iter()
            .map(|c| {
                let found: Vec<_> = all.iter().map(|a| horizon::state(c, &answers, a)).collect();
                let states: Vec<_> = found.iter().map(|(state, _)| *state).collect();
                let kinds: Vec<_> = all.iter().map(|a| horizon::kind(c, &answers, a)).collect();
                let mut slot = json!({"start":c.window.start,"end":c.window.end,"states":states,"kinds":kinds});
                if !c.repeats.is_empty() {
                    let busy: Vec<_> = found.iter().map(|(_, days)| *days).collect();
                    slot["conflicts"] = json!(busy);
                    slot["of"] = json!(c.repeats.len() + 1);
                }
                slot
            })
            .collect();
        tracing::info!(
            event = "calendar.schedule.compared",
            provider = "graph",
            attendees = people.len(),
            rooms = rooms.len(),
            more_rooms,
            delegated = shared::is_shared(&calendar),
            slots = slots.len(),
            requests = answers.len() * all.len().div_ceil(20),
            repeating = b["occurrences"].is_array(),
            elapsed_ms = started.elapsed().as_millis() as u64
        );
        Ok(
            json!({"action":"schedule","people":people,"rooms":rooms,"moreRooms":more_rooms,"slots":slots}),
        )
    }

    pub(super) fn check_room(&self, check: &Value) -> Result<()> {
        let search = Search::exact(check)?;
        let room = address(&val(check, "/address"))?;
        let answers = self.schedules(&search, std::slice::from_ref(&room))?;
        let free = search
            .candidates
            .iter()
            .all(|c| horizon::state(c, &answers, &room).0 == "free");
        if !free {
            tracing::warn!("Room check failed before calendar write");
            return Err(tr("The room is busy or unavailable. Find times again.").into());
        }
        Ok(())
    }
}
