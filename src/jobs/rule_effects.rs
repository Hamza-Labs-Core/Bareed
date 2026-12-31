//! Deliver committed local rule effects through the durable action queue.
use super::*;

pub(super) fn ready(s: &Store, account: &str, req: &Value) -> Result<bool> {
    // Wait for the provider to acknowledge the move and assign the new
    // remote identity before asking it to purge the one message.
    Ok(req["body"]["type"] != "purge" || s.queued_actions(account, &val(req, "/id"))?.is_empty())
}

/// Runs what waits on the list. While the user works offline, only what this computer does
/// alone is taken off it.
pub(super) fn drain(s: &Store, account: &str) -> Result<()> {
    for (id, mut req) in s.list_queued_pending_actions(account)? {
        if req["op"] == "rule-effect" && ready(s, account, &req)? {
            // The rest stays on the list for the next start.
            if takes_no_more() {
                break;
            }
            let _claimed = Claimed::enter();
            if require_connection().is_err() && needs_connection(s, account, &req)? {
                continue;
            }
            req["_durableId"] = json!(id);
            run_durable(s, account, req, &Utc::now)?;
        }
    }
    Ok(())
}

pub(super) fn perform(
    s: &Store,
    account: &str,
    id: &str,
    action: &Value,
    now: DateTime<Utc>,
) -> Result<Value> {
    match action["type"].as_str() {
        Some("copy") => {
            let dest = required(action, "/value")?;
            return copy::copy_messages(s, account, &[id.to_owned()], None, &dest, now);
        }
        // Automatic mail that a sync did not get to. What was sent before is not sent again.
        Some("send") => {
            let ids = [id.to_owned()];
            let folder = SendFor::Folder(action["folder"].as_str());
            let report = send_for_rules(s, account, &ids, folder, now, false, false)?;
            return Ok(json!({"ok":true,"sent":report.sent}));
        }
        Some("purge") => {
            let folder = required(action, "/folder")?;
            let config = s.config(account)?;
            if crate::timed::folder(&config, "role", "trash").as_deref() != Some(folder.as_str())
                || !s
                    .record_if_present(account, "Mail", id)?
                    .is_some_and(|m| m["folder"] == folder)
                || !s.queued_actions(account, id)?.is_empty()
            {
                return Ok(json!({"skipped":true}));
            }
            let op = if config["provider"] == "proton-native" {
                "proton-purge"
            } else {
                "ribbon-delete"
            };
            return run_at(
                s,
                account,
                json!({"op":op,"id":id,"body":{"folder":folder,"purge":true}}),
                now,
            );
        }
        Some("show alert" | "play sound")
            if crate::alerts::PREFS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .quiet_now() =>
        {
            return Ok(json!({"skipped":true}));
        }
        Some("show alert") => {
            #[cfg(not(test))]
            {
                let title = crate::i18n::tr("Bareed");
                let text = crate::i18n::tr("A message matched a local rule.");
                #[cfg(windows)]
                crate::tray::notify(title, text);
                #[cfg(unix)]
                crate::unix::notify(title, text);
            }
        }
        Some("play sound") => {
            #[cfg(all(windows, not(test)))]
            {
                #[link(name = "user32")]
                extern "system" {
                    fn MessageBeep(kind: u32) -> i32;
                }
                // SAFETY: The system notification sound takes a scalar only.
                unsafe {
                    MessageBeep(0x40);
                }
            }
            #[cfg(all(unix, not(test)))]
            {
                #[cfg(target_os = "macos")]
                let sound = ("afplay", &["/System/Library/Sounds/Glass.aiff"][..]);
                #[cfg(not(target_os = "macos"))]
                let sound = ("canberra-gtk-play", &["-i", "message-new-email"][..]);
                if !std::process::Command::new(sound.0)
                    .args(sound.1)
                    .status()?
                    .success()
                {
                    return Err(crate::i18n::tr("Could not play the notification sound.").into());
                }
            }
        }
        _ => return Err(crate::i18n::tr("Unknown mail action").into()),
    }
    Ok(json!({"ok":true}))
}
