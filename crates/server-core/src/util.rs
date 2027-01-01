//! Crate-root shared helpers used by both the MCP and OAuth modules.

use std::time::{SystemTime, UNIX_EPOCH};

/// Unix epoch seconds; falls back to 0 if the system clock is before the
/// epoch.
pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}
