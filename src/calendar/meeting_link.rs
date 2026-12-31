//! The online meeting of an event, whichever service it is with: Teams as
//! Microsoft names it, Google Meet as its calendar names it, or a link to a
//! known service in the place or the text of the event. A link of any other
//! service counts where it is the whole place, or where the text says that it
//! is the way into the meeting.
use super::{editor, meeting_url};
use crate::{store::val, Result};
use serde_json::{json, Value};

/// What stands before the link in the text of an event, in each language of
/// Bareed: the event may be read in another one than it was written in.
const LABELS: [&str; 2] = ["Meeting link:", "رابط الاجتماع:"];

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

/// The address `text` starts with, and what comes after it.
fn first_url(text: &str) -> (String, &str) {
    // Text and HTML both end a link here. `&amp;` is part of one in HTML.
    let ends = |c: char| c.is_whitespace() || c.is_control() || "\"'<>\\()[]{}|^`".contains(c);
    let end = text.find(ends).unwrap_or(text.len());
    let raw = text[..end]
        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
        .replace("&amp;", "&");
    (raw, &text[end.max("https://".len())..])
}
/// Links to known services in `text`, which may be HTML.
fn in_text(text: &str) -> Option<Link> {
    let mut rest = text;
    while let Some(at) = rest.find("https://") {
        let (raw, after) = first_url(&rest[at..]);
        if let Some(link) = Link::read(&raw).filter(|l| l.service != Service::Other) {
            return Some(link);
        }
        rest = after;
    }
    None
}
/// The link `text` calls the way into the meeting, whichever service it is.
fn labelled(text: &str) -> Option<Link> {
    LABELS
        .iter()
        .flat_map(|label| {
            text.match_indices(*label)
                .map(move |(at, _)| &text[at + label.len()..])
        })
        .find_map(|mut rest| {
            // Tags, spaces and the brackets of a link written as text.
            loop {
                rest = rest.trim_start_matches(|c: char| c.is_whitespace() || "[(<".contains(c));
                rest = match rest.strip_prefix("&nbsp;") {
                    Some(after) => after,
                    None if rest.starts_with("https://") => break,
                    None => {
                        // Only inside a tag may anything come before the link.
                        let tag = rest.starts_with(['a', 's', 'b', 'u', '/', 'f', 'i']);
                        let (inside, after) = rest.split_once('>').filter(|_| tag)?;
                        if inside.len() > 4096 || inside.contains('<') {
                            return None;
                        }
                        after
                    }
                };
            }
            Link::read(&first_url(rest).0)
        })
}
/// The link that is all there is in a place.
fn whole(place: &str) -> Option<Link> {
    let place = place.trim();
    let (raw, after) = place.starts_with("https://").then(|| first_url(place))?;
    (after.is_empty() && raw == place).then(|| Link::read(&raw))?
}
/// The line that keeps a link in the text of an event.
fn line(link: &Link, html: bool) -> String {
    let label = if link.service == Service::Other {
        format!("{} ", crate::i18n::tr("Meeting link:"))
    } else {
        String::new()
    };
    if html {
        let shown = crate::print::escape_html(&link.url);
        format!("<p>{label}<a href=\"{shown}\">{shown}</a></p>")
    } else {
        format!("{label}{}", link.url)
    }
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
    let body = val(event, "/body/content");
    let place = val(event, "/location/displayName");
    let known = [
        &val(event, "/url"),
        &place,
        &val(event, "/location/locationUri"),
        &body,
    ];
    known
        .iter()
        .find_map(|text| in_text(text))
        .or_else(|| labelled(&body))
        .or_else(|| whole(&place))
}

/// `text` with each of the first ones replaced by its second, in one pass: what
/// was put in is not looked at again, though it may begin with what it replaced.
/// Where several fit, the earlier in `pairs` counts.
fn swapped(text: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(next) = rest.chars().next() {
        let fits = pairs
            .iter()
            .find(|(old, _)| !old.is_empty() && rest.starts_with(old));
        if let Some((old, new)) = fits {
            out.push_str(new);
            rest = &rest[old.len()..];
        } else {
            out.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    out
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
    let given = Link {
        service: Service::of(&new),
        url: new.clone(),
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
            let other = Link {
                service: Service::of(&before),
                url: before.clone(),
            };
            // The whole line first: what names a link goes or stays with it.
            let rich = html_body(&value);
            let written = if new.is_empty() {
                String::new()
            } else {
                line(&given, rich)
            };
            let changed = swapped(
                &text,
                &[
                    (line(&other, rich).as_str(), written.as_str()),
                    (html.as_str(), new.as_str()),
                    (before.as_str(), new.as_str()),
                ],
            );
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
    let place = val(&place, "/displayName");
    if in_text(&place).or_else(|| whole(&place)).as_ref() == Some(&given) {
        return Ok(());
    }
    let mut body = current(event, "body");
    let text = val(&body, "/content");
    if in_text(&text).or_else(|| labelled(&text)).as_ref() == Some(&given) {
        return Ok(());
    }
    if !body.is_object() || html_body(&body) {
        body = json!({"contentType":"html","content":format!("{text}{}", line(&given, true))});
    } else {
        body["content"] = json!(format!("{text}\n{}", line(&given, false)).trim());
    }
    event["body"] = body;
    Ok(())
}
fn html_body(body: &Value) -> bool {
    val(body, "/contentType").eq_ignore_ascii_case("html")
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
        event["body"]["content"] = json!(format!("{text}{}", line(&link, true)));
    }
}
