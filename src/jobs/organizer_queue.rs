//! Sends the calendar, contact and task changes that waited for a connection.
//! What it is asked only: nothing is sent yet.
use super::*;
use crate::store::organizer_queue::{
    MutationKind, MutationState, OrganizerKind, OrganizerMutation, Resolution,
};

#[cfg(test)]
mod tests;

type Send<'a> = &'a mut dyn FnMut(Value) -> Result<Value>;

/// Whether a change can wait at all.
pub(super) fn deferrable(_b: &Value, _previous: &Value) -> bool {
    false
}
/// The request with temporary IDs replaced by those the server has given.
pub(super) fn follow(
    s: &Store,
    account: &str,
    kind: &str,
    b: &Value,
    id: &str,
) -> Result<(Value, String)> {
    Ok((b.clone(), s.organizer_id(account, kind, id)?))
}
/// The queue entry for a change that could not be sent.
pub(super) fn waiting(
    account: &str,
    kind: &str,
    request: &Value,
    previous: &Value,
    _sent: bool,
) -> Result<OrganizerMutation> {
    let collection =
        OrganizerKind::parse(kind).ok_or(crate::i18n::tr("Unsupported collection."))?;
    let id = val(request, "/id");
    let kept = request.clone();
    Ok(OrganizerMutation::new(
        account,
        "outlook",
        collection,
        MutationKind::Update,
        &id,
        kept,
    )
    .based_on(previous))
}
fn drain_with(
    _s: &Store,
    _account: &str,
    _kinds: &[OrganizerKind],
    _now: i64,
    _send: Send,
) -> Result<()> {
    Ok(())
}
