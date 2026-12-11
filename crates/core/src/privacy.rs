//! Tor privacy modes — port of `src/privacy.ts`.
//!
//! `off`      direct connections
//! `balanced` 5s Tor attempt, then fail-open direct
//! `strict`   fail-closed: Tor-only, never leaks (doubled timeouts apply)
//!
//! The modes take effect through the Tor transport (`tor.rs`, #135) when
//! `TOR_SOCKS` names a Tor proxy: relays, the bunker and wallet relays and
//! every server fetch follow them. Without a proxy they're inert except
//! for what the UI keeps off in strict (poster sniffs, inline video).

use serde::{Deserialize, Serialize};

use crate::config;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrivacyMode {
    #[default]
    Off,
    Balanced,
    Strict,
}

impl PrivacyMode {
    /// Tor gets larger read budgets everywhere (pool.ts doubles them).
    pub fn budget_multiplier(self) -> f64 {
        match self {
            Self::Off => 1.0,
            Self::Balanced | Self::Strict => 2.0,
        }
    }

    /// strict never falls back to direct on a failed Tor attempt.
    pub fn fail_closed(self) -> bool {
        matches!(self, Self::Strict)
    }
}

/// The mode from prefs.json (`privacy_mode`, privacy.ts). Core-side reader:
/// the preview fetch gate lives next to the fetch it guards — a future
/// caller of `fetch_link_preview` cannot bypass the UI's check. M5 wires
/// the full toggle; today only strict has a face in the UI.
pub fn privacy_mode() -> PrivacyMode {
    config::prefs()
        .as_deref()
        .and_then(|v| v.get("privacy_mode"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}
