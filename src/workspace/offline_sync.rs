//! The panel that settles changes made offline. It shows nothing yet.
use super::*;

impl Workspace {
    /// The job that carries out a choice.
    pub fn resolve_conflict(
        &mut self,
        _account: &str,
        _operation: &str,
        _choice: &str,
        _ui: &Desktop,
    ) -> Result<Option<Value>> {
        Ok(None)
    }
    pub fn conflict_resolved(
        &mut self,
        _result: std::result::Result<Value, String>,
        _ui: &Desktop,
    ) {
    }
}
