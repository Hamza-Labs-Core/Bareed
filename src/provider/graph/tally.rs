//! The votes on an Outlook message, counted from the replies in the mailbox,
//! and where Outlook can recall a sent message.
use super::*;
use crate::{i18n::tr, provider::graph::exchange::outlook_link};

/// More replies than this are not read for one count.
const MAX_REPLIES: usize = 1000;

/// One reply of a voter. The last one of each voter counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Vote {
    pub address: String,
    pub name: String,
    pub choice: String,
    pub at: String,
}

/// The count for each option, in the order they were offered, and who chose
/// what. An answer that was not offered is counted under its own name, as
/// Outlook does.
pub(crate) fn count(options: &[String], mut votes: Vec<Vote>, asked: usize) -> Value {
    votes.sort_by(|a, b| a.at.cmp(&b.at));
    let mut last: Vec<Vote> = vec![];
    for vote in votes {
        last.retain(|v| !v.address.eq_ignore_ascii_case(&vote.address));
        last.push(vote);
    }
    let mut names: Vec<String> = options.to_vec();
    for vote in &last {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&vote.choice)) {
            names.push(vote.choice.clone());
        }
    }
    let rows: Vec<Value> = names
        .iter()
        .map(|name| {
            let count = last
                .iter()
                .filter(|v| v.choice.eq_ignore_ascii_case(name))
                .count();
            json!({"name":name,"count":count})
        })
        .collect();
    let voters: Vec<Value> = last
        .iter()
        .rev()
        .map(|v| {
            let slot = names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(&v.choice))
                .unwrap_or(0);
            json!({"name":v.name,"address":v.address,"choice":v.choice,"slot":slot})
        })
        .collect();
    json!({"options":rows,"voters":voters,"asked":asked.max(last.len())})
}

impl Graph {
    /// The count for the vote that a message asks for or answers; `Null` when
    /// it has nothing to do with one.
    pub(super) fn vote_tally(&self, remote: &str) -> Result<Value> {
        let expand = format!(
            "singleValueExtendedProperties($filter=id eq '{}' or id eq '{}')",
            votes::OPTIONS,
            votes::RESPONSE
        );
        let this = self.req(
            "GET",
            &format!("/me/messages/{}", quote(remote)),
            &[("$select", "id,conversationId"), ("$expand", &expand)],
            None,
        )?;
        let conversation = val(&this, "/conversationId");
        if (votes::choices(&this).is_empty() && votes::response(&this).is_empty())
            || conversation.is_empty()
        {
            return Ok(Value::Null);
        }
        let filter = format!("conversationId eq '{}'", conversation.replace('\'', "''"));
        let mut asked = 0;
        let mut options = votes::choices(&this);
        let mut found = vec![];
        let mut read = 0;
        self.pages(
            "/me/messages",
            &[
                (
                    "$select",
                    "id,isDraft,from,receivedDateTime,toRecipients,ccRecipients",
                ),
                ("$filter", &filter),
                ("$expand", &expand),
                ("$top", "50"),
            ],
            |m| {
                read += 1;
                if read > MAX_REPLIES {
                    return Err(tr("This conversation is too long to count its votes.").into());
                }
                if m["isDraft"] == true {
                    return Ok(());
                }
                let offered = votes::choices(&m);
                if !offered.is_empty() {
                    let people = |list: &str| m[list].as_array().map_or(0, Vec::len);
                    asked = asked.max(people("toRecipients") + people("ccRecipients"));
                    options = offered;
                }
                let choice = votes::response(&m);
                let address = val(&m, "/from/emailAddress/address");
                if !choice.is_empty() && !address.is_empty() {
                    found.push(Vote {
                        address,
                        name: val(&m, "/from/emailAddress/name"),
                        choice: choice.to_owned(),
                        at: val(&m, "/receivedDateTime"),
                    });
                }
                Ok(())
            },
        )?;
        let tally = count(&options, found, asked);
        tracing::info!(
            event = "votes.counted",
            options = options.len(),
            voters = tally["voters"].as_array().map_or(0, Vec::len),
            messages = read,
            "Counted the votes of a conversation"
        );
        Ok(tally)
    }

    /// Where Outlook on the web shows exactly this sent message. Graph can't
    /// recall mail, so only Outlook can start it; nothing is claimed here.
    pub(super) fn recall_link(
        &self,
        config: &Value,
        remote: &str,
        message_id: &str,
    ) -> Result<Value> {
        if !crate::avatar::is_microsoft_work_account(config) {
            return Err(
                tr("Only Microsoft 365 work and school accounts can recall a message.").into(),
            );
        }
        let m = self.req(
            "GET",
            &format!("/me/messages/{}", quote(remote)),
            &[("$select", "webLink,isDraft,internetMessageId,from,sender")],
            None,
        )?;
        let own: Vec<String> = std::iter::once(val(config, "/email"))
            .chain(
                config["providerAliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            )
            .collect();
        let sent = ["from", "sender"].iter().any(|who| {
            let address = val(&m, &format!("/{who}/emailAddress/address"));
            own.iter().any(|a| a.eq_ignore_ascii_case(&address))
        });
        let link = val(&m, "/webLink");
        let same = message_id.is_empty() || val(&m, "/internetMessageId") == message_id;
        let ready = m["isDraft"] == false && sent && same && outlook_link(&link);
        tracing::info!(
            event = "recall.handoff",
            ready,
            "Checked a message for recall in Outlook"
        );
        if !ready {
            return Err(tr("Outlook can recall only a message you sent from this mailbox.").into());
        }
        Ok(json!({"action":"recall","link":link}))
    }
}
