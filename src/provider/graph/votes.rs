//! Outlook voting options and replies (MS-OXOMSG 2.2.1.74–75).
use super::*;
use crate::i18n::tr;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{Cursor, Read};

pub(super) const OPTIONS: &str = "Binary {00062008-0000-0000-C000-000000000046} Id 0x8520";
pub(super) const RESPONSE: &str = "String {00062008-0000-0000-C000-000000000046} Id 0x8524";

fn valid(option: &str) -> bool {
    !option.is_empty()
        && option.encode_utf16().count() <= 255
        && !option.chars().any(char::is_control)
        && crate::bidi::strip_bidi_controls(option) == option
}

pub(crate) fn parse(raw: &str) -> Result<Vec<&str>> {
    if raw.trim().is_empty() {
        return Ok(vec![]);
    }
    let choices: Vec<_> = raw.split([';', '؛']).map(str::trim).collect();
    let mut seen = std::collections::HashSet::new();
    if !(2..=32).contains(&choices.len())
        || choices
            .iter()
            .any(|s| !valid(s) || !seen.insert(s.to_lowercase()))
    {
        return Err(tr("Enter 2 to 32 different choices separated by semicolons.").into());
    }
    Ok(choices)
}

fn encode(options: &[&str]) -> String {
    let mut data = Vec::from(0x0102u16.to_le_bytes());
    data.extend((options.len() as u32).to_le_bytes());
    for (i, label) in options.iter().enumerate() {
        data.extend(4u32.to_le_bytes());
        // The legacy one-byte representation precedes the Unicode section.
        let ansi: Vec<_> = label
            .chars()
            .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
            .collect();
        data.push(ansi.len() as u8);
        data.extend(&ansi);
        data.extend(b"\x08IPM.Note\x00");
        data.push(ansi.len() as u8);
        data.extend(ansi);
        data.extend([0u8; 5]);
        for word in [0, 1, 2, 2, i as u32 + 1, u32::MAX] {
            data.extend(word.to_le_bytes());
        }
    }
    data.extend(0x0104u16.to_le_bytes());
    for label in options {
        for _ in 0..2 {
            data.push(label.encode_utf16().count() as u8);
            data.extend(label.encode_utf16().flat_map(u16::to_le_bytes));
        }
    }
    STANDARD.encode(data)
}

fn decode(raw: &str) -> Option<Vec<String>> {
    if raw.len() > 256 * 1024 {
        return None;
    }
    let mut data = Cursor::new(STANDARD.decode(raw).ok()?);
    fn take<const N: usize>(data: &mut Cursor<Vec<u8>>) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        data.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }
    fn label(data: &mut Cursor<Vec<u8>>) -> Option<String> {
        let [n] = take(data)?;
        let chars = (0..n)
            .map(|_| Some(u16::from_le_bytes(take(data)?)))
            .collect::<Option<Vec<_>>>()?;
        String::from_utf16(&chars).ok()
    }
    if u16::from_le_bytes(take(&mut data)?) != 0x0102 {
        return None;
    }
    let count = u32::from_le_bytes(take(&mut data)?);
    if count > 128 {
        return None;
    }
    let mut verbs = Vec::new();
    for _ in 0..count {
        verbs.push(u32::from_le_bytes(take(&mut data)?));
        for _ in 0..4 {
            let [n] = take(&mut data)?;
            data.set_position(data.position() + u64::from(n));
        }
        take::<29>(&mut data)?;
    }
    if u16::from_le_bytes(take(&mut data)?) != 0x0104 {
        return None;
    }
    let mut options = Vec::new();
    for verb in verbs {
        let text = label(&mut data)?;
        let repeated = label(&mut data)?;
        if verb == 4 {
            if !valid(&text) || text != repeated {
                return None;
            }
            options.push(text);
        }
    }
    Some(options)
}

pub(super) fn property<'a>(message: &'a Value, id: &str) -> &'a str {
    message["singleValueExtendedProperties"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["id"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(id)))
        .and_then(|p| p["value"].as_str())
        .unwrap_or_default()
}

pub(super) fn choices(message: &Value) -> Vec<String> {
    decode(property(message, OPTIONS)).unwrap_or_default()
}

pub(super) fn response(message: &Value) -> &str {
    let reply = property(message, RESPONSE);
    if valid(reply) { reply } else { "" }
}

pub(super) fn apply(draft: &Value, msg: &mut Value) -> Result<()> {
    let choices = parse(draft["voting"].as_str().unwrap_or_default())?;
    let reply = val(draft, "/voteResponse");
    let prop = if !reply.is_empty() {
        if !valid(&reply) || !choices.is_empty() {
            return Err(tr("Check the voting options.").into());
        }
        json!({"id":RESPONSE,"value":reply})
    } else if !choices.is_empty() {
        json!({"id":OPTIONS,"value":encode(&choices)})
    } else {
        return Ok(());
    };
    if let Some(list) = msg["singleValueExtendedProperties"].as_array_mut() {
        list.push(prop)
    } else {
        msg["singleValueExtendedProperties"] = json!([prop])
    }
    tracing::debug!(
        choice_count = choices.len(),
        response = !reply.is_empty(),
        "Prepared Outlook voting properties"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_and_invalid_verbs_do_not_offer_a_vote() {
        let encoded = STANDARD.decode(encode(&["One", "Two"])).unwrap();
        for end in 0..encoded.len() {
            assert!(decode(&STANDARD.encode(&encoded[..end])).is_none());
        }
        assert!(parse("أوافق؛لا أوافق").is_ok());
    }
}
