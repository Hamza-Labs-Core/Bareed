//! The online meeting of an event, whichever service it is with: Teams as
//! Microsoft names it, Google Meet as its calendar names it, or a link to a
//! known service in the place or the text of the event.
use super::{editor, meeting_url};
use crate::{store::val, Result};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Teams,
    Meet,
    Zoom,
    Other,
}
impl Service {
    /// The service's own name, the same in every language.
    pub fn name(self) -> &'static str {
        match self {
            Self::Teams => "Microsoft Teams",
            Self::Meet => "Google Meet",
            Self::Zoom => "Zoom",
            Self::Other => "",
        }
    }
    fn of(link: &str) -> Self {
        let Ok(url) = url::Url::parse(link) else {
            return Self::Other;
        };
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let path = url.path();
        let within = |domain: &str| {
            host == domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|rest| rest.ends_with('.'))
        };
        if matches!(host.as_str(), "teams.microsoft.com" | "teams.live.com")
            && (path.starts_with("/l/meetup-join/") || path.starts_with("/meet/"))
        {
            Self::Teams
        } else if host == "meet.google.com" && path.len() > 1 {
            Self::Meet
        } else if (within("zoom.us") || within("zoomgov.com"))
            && ["/j/", "/my/", "/w/", "/s/"]
                .iter()
                .any(|p| path.starts_with(p))
        {
            Self::Zoom
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub service: Service,
    pub url: String,
}
impl Link {
    fn read(raw: &str) -> Option<Self> {
        let url = meeting_url(raw)?;
        Some(Self {
            service: Service::of(&url),
            url,
        })
    }
}

/// Links to known services in `text`, which may be HTML.
fn in_text(text: &str) -> Option<Link> {
    // Text and HTML both end a link here. `&amp;` is part of one in HTML.
    let ends = |c: char| c.is_whitespace() || c.is_control() || "\"'<>\\()[]{}|^`".contains(c);
    let mut rest = text;
    while let Some(at) = rest.find("https://") {
        let from = &rest[at..];
        let end = from.find(ends).unwrap_or(from.len());
        let raw = from[..end]
            .trim_end_matches(['.', ',', ';', ':', '!', '?'])
            .replace("&amp;", "&");
        if let Some(link) = Link::read(&raw).filter(|l| l.service != Service::Other) {
            return Some(link);
        }
        rest = &from[end.max("https://".len())..];
    }
    None
}

/// The meeting to join, if the event has one.
pub fn find(event: &Value) -> Option<Link> {
    // What the provider names is the meeting, whatever its address.
    let named = [
        "/onlineMeeting/joinUrl",
        "/onlineMeetingUrl",
        "/hangoutLink",
    ];
    if let Some(link) = named.iter().find_map(|p| Link::read(&val(event, p))) {
        return Some(link);
    }
    let entries = event["conferenceData"]["entryPoints"].as_array();
    if let Some(link) = entries
        .into_iter()
        .flatten()
        .filter(|e| e["entryPointType"] == "video")
        .find_map(|e| Link::read(&val(e, "/uri")))
    {
        return Some(link);
    }
    [
        "/url",
        "/location/displayName",
        "/location/locationUri",
        "/body/content",
    ]
    .iter()
    .find_map(|p| in_text(&val(event, p)))
}

/// Puts another link in place of the one `old` has, or adds it: where there is
/// no place the link is the place, else it goes below the agenda. An empty
/// `link` takes the old one away.
pub fn attach(event: &mut Value, old: &Value, link: &str) -> Result<()> {
    let link = link.trim();
    let new = if link.is_empty() {
        String::new()
    } else {
        meeting_url(link).ok_or(crate::i18n::tr(
            "Enter a meeting link that starts with https://.",
        ))?
    };
    let before = find(old).map(|l| l.url);
    let current = |event: &Value, field: &str| {
        if event[field].is_null() {
            old[field].clone()
        } else {
            event[field].clone()
        }
    };
    let mut replaced = false;
    if let Some(before) = before.filter(|b| *b != new) {
        for (field, key) in [("location", "displayName"), ("body", "content")] {
            let mut value = current(event, field);
            let text = val(&value, &format!("/{key}"));
            let html = before.replace('&', "&amp;");
            let changed = text.replace(&html, &new).replace(&before, &new);
            if changed != text {
                value[key] = json!(changed.trim());
                event[field] = value;
                replaced = true;
            }
        }
    }
    if new.is_empty() || replaced {
        return Ok(());
    }
    let place = current(event, "location");
    if val(&place, "/displayName").trim().is_empty() {
        event["location"] = json!({"displayName":new});
        return Ok(());
    }
    let mut body = current(event, "body");
    let text = val(&body, "/content");
    if text.contains(&new) {
        return Ok(());
    }
    if !body.is_object() || val(&body, "/contentType").eq_ignore_ascii_case("html") {
        let shown = crate::print::escape_html(&new);
        body = json!({"contentType":"html","content":format!("{text}<p><a href=\"{shown}\">{shown}</a></p>")});
    } else {
        body["content"] = json!(format!("{text}\n{new}").trim());
    }
    event["body"] = body;
    Ok(())
}

/// Keeps the way into the meeting in an agenda that was written anew:
/// Outlook drops an online meeting whose link left the text.
pub fn keep(event: &mut Value, old: &Value) {
    if !event["body"].is_object() || old["body"].is_null() {
        return;
    }
    let Some(link) = find(old) else { return };
    let had = editor::agenda(old).contains(&link.url)
        || val(old, "/body/content").contains(&link.url.replace('&', "&amp;"));
    let text = val(event, "/body/content");
    let shown = crate::print::escape_html(&link.url);
    if had && !text.contains(&link.url) && !text.contains(&shown) {
        event["body"]["content"] = json!(format!("{text}<p><a href=\"{shown}\">{shown}</a></p>"));
    }
}
