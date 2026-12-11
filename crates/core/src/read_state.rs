//! Read state — port of `src/read-state.ts`: monotonic high-waters per
//! account, persisted 0600. The web app kept these in a client cookie; the
//! desktop keeps them on disk (same advance-only semantics).

use serde::{Deserialize, Serialize};

use crate::config;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReadState {
    /// Newest notification seen (UNIX secs).
    #[serde(default)]
    pub notif: u64,
    /// Newest following-feed note marked seen (UNIX secs).
    #[serde(default)]
    pub feed: u64,
    /// Last time a surface's store was deep-filled (bootstrap skip marker),
    /// keyed by the surface's kind set — the joined catalog for the
    /// timeline, "30023" for the articles shelf. One shared flag would let
    /// a warm timeline starve a cold shelf's relay deep-fill.
    #[serde(default)]
    pub warm_at: std::collections::HashMap<String, u64>,
    /// Newest note seen at the last home view (home-dot marker).
    #[serde(default)]
    pub feed_seen: u64,
    /// When each direct-message conversation was last read (UNIX secs):
    /// account (hex) to peer (hex). Times only, never message text.
    #[serde(default)]
    pub dm_read: std::collections::HashMap<String, std::collections::HashMap<String, u64>>,
}

pub fn load() -> ReadState {
    std::fs::read_to_string(config::state_file(config::files::READ_STATE))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Advance-only write (read-state.ts: monotonic).
pub fn advance(update: impl FnOnce(&mut ReadState)) {
    let mut state = load();
    update(&mut state);
    if let Ok(body) = serde_json::to_string(&state) {
        if let Some(parent) = config::data_dir_parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = crate::sidecar::try_write_atomic(
            &config::state_file(config::files::READ_STATE),
            body.as_bytes(),
        );
    }
}
