//! The votes on an Outlook message, counted from the replies in the mailbox,
//! and where Outlook can recall a sent message.
use super::*;
use crate::{i18n::tr, provider::graph::exchange::outlook_link};

/// More replies than this are not read for one count.
const MAX_REPLIES: usize = 1000;
/// Where Exchange keeps `In-Reply-To` and `References`.
const IN_REPLY_TO: &str = "String 0x1042";
const REFERENCES: &str = "String 0x1039";

/// One reply of a voter. The last one of each voter counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vote {
    pub address: String,
    pub name: String,
    pub choice: String,
    pub at: String,
}

/// A message that offers votes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Poll {
    /// Its Message-ID, without which only dates tell what answers it.
    pub id: String,
    pub options: Vec<String>,
    pub at: String,
    pub asked: usize,
}

/// A vote with what its message says it answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    pub vote: Vote,
    /// The Message-ID of the message with the vote.
    pub id: String,
    /// `In-Reply-To`, then `References` from the last to the first.
    pub parents: Vec<String>,
}

fn same_id(a: &str, b: &str) -> bool {
    !a.is_empty() && a == b
}

fn offers(poll: &Poll, choice: &str) -> bool {
    poll.options.iter().any(|o| o.eq_ignore_ascii_case(choice))
}

/// The poll of the conversation that an answer is for: the one it replies to,
/// or, when the message doesn't say, the last one before it that offered its
/// choice. An answer to a poll that isn't here has none.
fn poll_of(polls: &[Poll], answer: &Answer) -> Option<usize> {
    let named = answer.parents.iter().enumerate().find_map(|(n, id)| {
        // Further back than what it replies to there can be a poll that this
        // one only follows: then the choice has to be one of its options.
        polls
            .iter()
            .position(|p| same_id(&p.id, id) && (n == 0 || offers(p, &answer.vote.choice)))
    });
    if named.is_some() {
        return named.filter(|i| polls[*i].at <= answer.vote.at);
    }
    // A message that names what it answers, when every poll here has a name,
    // answers something else.
    if !answer.parents.is_empty() && polls.iter().all(|p| p.id.starts_with('<')) {
        return None;
    }
    polls
        .iter()
        .enumerate()
        .filter(|(_, p)| p.at <= answer.vote.at && offers(p, &answer.vote.choice))
        .max_by(|(_, a), (_, b)| a.at.cmp(&b.at))
        .map(|(i, _)| i)
}

/// Counts one poll of a conversation: the message `open` if it is a poll, or
/// the poll that `open` answers. When that poll isn't in the mailbox, as for
/// a voter who deleted it, the answers to the same message are counted.
pub(crate) fn tally(polls: &[Poll], answers: Vec<Answer>, open: &str) -> Value {
    // A message kept in two folders is one poll.
    let mut once: Vec<Poll> = vec![];
    for poll in polls {
        if let Some(at) = once.iter().position(|p| same_id(&p.id, &poll.id)) {
            once[at].asked = once[at].asked.max(poll.asked);
        } else {
            once.push(poll.clone());
        }
    }
    let opened = answers.iter().find(|a| same_id(&a.id, open)).cloned();
    let target = once
        .iter()
        .position(|p| same_id(&p.id, open))
        .or_else(|| poll_of(&once, opened.as_ref()?));
    if let Some(target) = target {
        let found = answers
            .into_iter()
            .filter(|a| poll_of(&once, a) == Some(target))
            .map(|a| a.vote)
            .collect();
        let poll = &once[target];
        return count(&poll.options, found, poll.asked);
    }
    let Some(opened) = opened else {
        return Value::Null;
    };
    let parent = opened.parents.first();
    let found = answers
        .into_iter()
        .filter(|a| same_id(&a.id, open) || (parent.is_some() && a.parents.first() == parent))
        .map(|a| a.vote)
        .collect();
    count(&[], found, 0)
}

/// How a message is named here: by its Message-ID, or else by the server's
/// own name for it, which nothing can answer.
fn name(message: &Value) -> String {
    let id = val(message, "/internetMessageId");
    if id.trim().is_empty() {
        val(message, "/id")
    } else {
        id.trim().to_owned()
    }
}

/// The Message-IDs in a header, in its order.
fn ids(header: &str) -> Vec<String> {
    header
        .split_inclusive('>')
        .filter_map(|part| Some(part[part.find('<')?..].trim().to_owned()))
        .filter(|id| id.len() > 2 && id.ends_with('>'))
        .collect()
}

/// What a message says it answers, the nearest first.
fn parents(message: &Value) -> Vec<String> {
    let mut all = ids(votes::property(message, IN_REPLY_TO));
    let mut thread = ids(votes::property(message, REFERENCES));
    thread.reverse();
    all.extend(thread);
    all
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
            "singleValueExtendedProperties($filter=id eq '{}' or id eq '{}' or id eq '{IN_REPLY_TO}' or id eq '{REFERENCES}')",
            votes::OPTIONS,
            votes::RESPONSE
        );
        let this = self.req(
            "GET",
            &format!("/me/messages/{}", quote(remote)),
            &[
                ("$select", "id,conversationId,internetMessageId"),
                ("$expand", &expand),
            ],
            None,
        )?;
        let conversation = val(&this, "/conversationId");
        if (votes::choices(&this).is_empty() && votes::response(&this).is_empty())
            || conversation.is_empty()
        {
            return Ok(Value::Null);
        }
        let filter = format!("conversationId eq '{}'", conversation.replace('\'', "''"));
        let open = name(&this);
        let (mut polls, mut answers) = (vec![], vec![]);
        let mut read = 0;
        self.pages(
            "/me/messages",
            &[
                (
                    "$select",
                    "id,isDraft,from,receivedDateTime,toRecipients,ccRecipients,internetMessageId",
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
                let (id, at) = (name(&m), val(&m, "/receivedDateTime"));
                let options = votes::choices(&m);
                if !options.is_empty() {
                    let people = |list: &str| m[list].as_array().map_or(0, Vec::len);
                    polls.push(Poll {
                        id: id.clone(),
                        options,
                        at: at.clone(),
                        asked: people("toRecipients") + people("ccRecipients"),
                    });
                }
                let choice = votes::response(&m);
                let address = val(&m, "/from/emailAddress/address");
                if !choice.is_empty() && !address.is_empty() {
                    answers.push(Answer {
                        vote: Vote {
                            address,
                            name: val(&m, "/from/emailAddress/name"),
                            choice: choice.to_owned(),
                            at,
                        },
                        id,
                        parents: parents(&m),
                    });
                }
                Ok(())
            },
        )?;
        let (offered, answered) = (polls.len(), answers.len());
        let tally = tally(&polls, answers, &open);
        tracing::info!(
            event = "votes.counted",
            polls = offered,
            answers = answered,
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
