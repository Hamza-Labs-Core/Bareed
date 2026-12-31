//! Quick Parts: pieces of messages kept with their formatting, tables and
//! pictures, to put in other messages of the account.
use super::*;
use crate::rich_editor::table;
use crate::ComposePart;
use base64::{engine::general_purpose::STANDARD, Engine};

/// All Quick Parts of an account are one record, so none may be huge.
pub(super) const MAX_PICTURE_BYTES: usize = 5 << 20;
const MAX_CATEGORY: usize = 40;

/// What the list says about one, read once when the list is loaded.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Summary {
    pub name: String,
    pub category: String,
    pub plain: String,
    pub pictures: usize,
    pub table: bool,
}

/// One read back, ready to insert.
#[derive(Clone, Debug, Default)]
pub(super) struct Part {
    pub category: String,
    pub payload: ClipboardPayload,
    /// ID in the blocks, file name and bytes.
    pub pictures: Vec<(String, String, Vec<u8>)>,
}

pub(super) fn category(raw: &str) -> String {
    let clean = crate::bidi::strip_bidi_controls(raw);
    clean
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CATEGORY)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The text to store. `picture` gives a picture's name and bytes.
pub(super) fn encode(
    payload: &ClipboardPayload,
    raw_category: &str,
    picture: impl Fn(&str) -> Option<(String, Vec<u8>)>,
) -> Result<String, &'static str> {
    let mut pictures = vec![];
    let mut total = 0;
    for id in payload.picture_ids() {
        let (name, bytes) = picture(&id).ok_or("A picture in this text is no longer available.")?;
        total += bytes.len();
        if total > MAX_PICTURE_BYTES {
            return Err("The pictures in a Quick Part can take up to 5 MB.");
        }
        pictures.push(json!({"id":id,"name":name,"data":STANDARD.encode(bytes)}));
    }
    let mut kept = json!({});
    RichDocument::from_blocks(payload.blocks.clone()).save_to_draft(&mut kept);
    Ok(json!({
        "bareedPart": 1,
        "category": category(raw_category),
        "plain": payload.plain,
        "richDoc": kept["richDoc"],
        "pictures": pictures,
    })
    .to_string())
}

/// Reads one. A template saved before Quick Parts kept formatting is its text.
pub(super) fn decode(raw: &str) -> Part {
    let as_text = || Part {
        payload: ClipboardPayload {
            plain: raw.to_owned(),
            ..Default::default()
        },
        ..Default::default()
    };
    let Some(stored) = serde_json::from_str::<Value>(raw)
        .ok()
        .filter(|v| v["bareedPart"] == 1)
    else {
        return as_text();
    };
    let plain = stored["plain"].as_str().unwrap_or("").to_owned();
    // The editor checks links, fonts and sizes of a stored document itself.
    let blocks = RichDocument::try_open_from_draft(&plain, &json!({"richDoc":stored["richDoc"]}))
        .map(|doc| doc.blocks().to_vec())
        .unwrap_or_default();
    let pictures = stored["pictures"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            Some((
                p["id"].as_str()?.to_owned(),
                p["name"].as_str().unwrap_or("").to_owned(),
                STANDARD.decode(p["data"].as_str()?).ok()?,
            ))
        })
        .collect();
    Part {
        category: category(stored["category"].as_str().unwrap_or("")),
        payload: ClipboardPayload {
            plain,
            blocks,
            ..Default::default()
        },
        pictures,
    }
}

pub(super) fn summary(name: &str, raw: &str) -> Summary {
    let part = decode(raw);
    Summary {
        name: name.to_owned(),
        category: part.category,
        pictures: part.pictures.len(),
        table: part
            .payload
            .blocks
            .iter()
            .any(|b| table::is_table_kind(b.kind)),
        plain: part.payload.plain,
    }
}

/// The names of the categories, in order.
pub(super) fn categories(all: &[Summary]) -> Vec<String> {
    let mut names: Vec<String> = all
        .iter()
        .map(|p| p.category.clone())
        .filter(|c| !c.is_empty())
        .collect();
    names.sort_by_key(|c| c.to_lowercase());
    names.dedup();
    names
}

/// The ones of a category (all without one) whose name or text has the words.
pub(super) fn matching<'a>(
    all: &'a [Summary],
    in_category: Option<&str>,
    query: &str,
) -> Vec<&'a Summary> {
    let query = crate::search::normalize(query);
    let words: Vec<&str> = query.split_whitespace().collect();
    all.iter()
        .filter(|p| in_category.is_none_or(|c| p.category == c))
        .filter(|p| {
            let text = crate::search::normalize(&format!("{} {} {}", p.name, p.category, p.plain));
            words.iter().all(|w| text.contains(w))
        })
        .collect()
}

pub(super) fn row(p: &Summary) -> ComposePart {
    let mut about: Vec<String> = vec![];
    if !p.category.is_empty() {
        about.push(crate::bidi::safe_identity(&p.category));
    }
    if p.table {
        about.push(i18n::tr("Table").into());
    }
    if p.pictures > 0 {
        about.push(i18n::tr1("Pictures: {}", &p.pictures));
    }
    let start: String = p.plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let start: String = start.replace('\u{FFFC}', "").chars().take(120).collect();
    if !start.is_empty() {
        about.push(crate::bidi::strip_bidi_controls(&start));
    }
    ComposePart {
        name: p.name.as_str().into(),
        category: p.category.as_str().into(),
        about: about.join(" · ").into(),
    }
}

impl DraftSession {
    /// The selection as text to store.
    pub(super) fn part_of_selection(&self, raw_category: &str) -> Result<String, &'static str> {
        encode(&self.doc.copy(), raw_category, |id| {
            let file = self
                .files
                .iter()
                .find(|f| f.id == id)
                .or_else(|| self.picture_vault.get(id).map(|(_, f)| f))?;
            let bytes = file
                .raw_bytes
                .as_ref()
                .map(|b| b.to_vec())
                .or_else(|| file.picked.as_ref().map(|p| p.bytes.clone()))?;
            Some((file.name.clone(), bytes))
        })
    }
}

/// Puts one in the message at the cursor. The status says why it can't.
pub(super) fn insert(id: u64, raw: &str) -> bool {
    let part = decode(raw);
    let pictures = part
        .pictures
        .into_iter()
        .map(|(key, name, bytes)| {
            let preview = decode_rgba_off_thread(&bytes).map(|(rgba, w, h)| {
                let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
                (Image::from_rgba8(buffer), w, h)
            });
            let file = SessionFile {
                id: key.clone(),
                name,
                size: bytes.len() as u64,
                kind: AttachmentKind::InlineBody,
                picked: None,
                raw_bytes: Some(Arc::new(bytes)),
                preview,
            };
            (key, file)
        })
        .collect::<HashMap<_, _>>();
    let count = pictures.len();
    let inserted = paste_rich_entry_into_session(
        id,
        &RichClipboardEntry {
            payload: part.payload,
            pictures,
            ..Default::default()
        },
    );
    if inserted {
        with_session(id, |s| s.status = i18n::tr("Template inserted.").into());
    }
    tracing::info!(inserted, pictures = count, "Quick Part insertion finished");
    inserted
}
