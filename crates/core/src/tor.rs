//! The Tor transport (DESIGN.md D7, #135): which connections go through
//! Tor, and dialing them.
//!
//! Tor is used when `TOR_SOCKS` names a Tor SOCKS proxy (`tor:9050`,
//! `socks5h://127.0.0.1:9050`); without it every mode is inert, as in
//! satori-web 0.7. Then, by the privacy mode (`privacy.rs`):
//!
//! - `.onion` hosts always go through Tor, the only way to reach them.
//! - **off**: everything else connects directly.
//! - **balanced**: relays and server fetches try Tor for five seconds, then
//!   connect directly (fail open).
//! - **strict**: everything goes through Tor, with no fallback (fail
//!   closed).
//!
//! Hosts on your own network (loopback, private addresses, single-label
//! names like `relay`, `.local`) can't be reached over Tor, so they always
//! connect directly; the private local relay is one of them.
//!
//! Every connection to a host gets that host's own circuit: the SOCKS
//! username names the host, and Tor's `IsolateSOCKSAuth` (on by default)
//! keeps different usernames apart, so one exit can't link the relays and
//! servers you talk to.
//!
//! The dialing itself happens in the screening SOCKS server (`socks.rs`),
//! which every relay and, under Tor, every HTTP fetch already passes
//! through: one place decides Tor or direct, and the direct path keeps its
//! SSRF screen.

use std::sync::OnceLock;
use std::time::Duration;

use crate::privacy::{PrivacyMode, privacy_mode};

/// How long balanced mode gives Tor before connecting directly.
pub const BALANCED_TRY: Duration = Duration::from_secs(5);

/// How long a Tor connection may take to open. Circuits are slow to build,
/// so this is double the direct budget.
pub const TOR_CONNECT: Duration = Duration::from_secs(20);

/// How a connection to a host is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Direct,
    Tor,
    /// Tor first, then directly if Tor doesn't connect in time.
    TorThenDirect,
    /// No way to connect: an `.onion` host without Tor.
    Refuse,
}

/// Tests set the proxy and mode here instead of the environment and prefs.
#[cfg(test)]
pub(crate) static TEST_SETUP: parking_lot::Mutex<Option<(Option<&'static str>, PrivacyMode)>> =
    parking_lot::Mutex::new(None);

/// The Tor SOCKS proxy (`host:port`), from `TOR_SOCKS`.
pub fn proxy() -> Option<&'static str> {
    #[cfg(test)]
    if let Some((proxy, _)) = *TEST_SETUP.lock() {
        return proxy;
    }
    static PROXY: OnceLock<Option<String>> = OnceLock::new();
    PROXY
        .get_or_init(|| {
            std::env::var("TOR_SOCKS")
                .ok()
                .and_then(|v| parse_proxy(&v))
        })
        .as_deref()
}

/// `socks5h://tor:9050`, `socks5://…` or a bare `host:port`, as `host:port`.
fn parse_proxy(value: &str) -> Option<String> {
    let v = value.trim();
    let v = v
        .strip_prefix("socks5h://")
        .or_else(|| v.strip_prefix("socks5://"))
        .unwrap_or(v);
    let v = v.trim_end_matches('/');
    let (host, port) = v.rsplit_once(':')?;
    if host.is_empty() || port.parse::<u16>().is_err() || v.contains('@') {
        return None;
    }
    Some(v.to_string())
}

/// Whether Tor can be used at all.
pub fn available() -> bool {
    proxy().is_some()
}

pub fn is_onion(host: &str) -> bool {
    host.trim_end_matches('.')
        .to_ascii_lowercase()
        .ends_with(".onion")
}

/// A host on your own network, which Tor can't reach.
pub fn is_local(host: &str) -> bool {
    let h = host
        .trim_end_matches('.')
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return !crate::net_guard::is_public_ip(&ip);
    }
    h == "localhost"
        || !h.contains('.')
        || [".localhost", ".local", ".lan", ".internal", ".home.arpa"]
            .iter()
            .any(|s| h.ends_with(s))
}

/// How to connect to `host` under the current mode.
pub fn route(host: &str) -> Route {
    #[cfg(test)]
    if let Some((proxy, mode)) = *TEST_SETUP.lock() {
        return route_with(host, proxy.is_some(), mode);
    }
    route_with(host, available(), privacy_mode())
}

fn route_with(host: &str, tor: bool, mode: PrivacyMode) -> Route {
    if is_onion(host) {
        return if tor { Route::Tor } else { Route::Refuse };
    }
    if !tor || is_local(host) {
        return Route::Direct;
    }
    match mode {
        PrivacyMode::Off => Route::Direct,
        PrivacyMode::Balanced => Route::TorThenDirect,
        PrivacyMode::Strict => Route::Tor,
    }
}

/// The host of a URL, for [`route`].
pub fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
}

/// Whether a connection to `url` must pass through the transport (Tor, or
/// Tor then direct) instead of dialing directly.
pub fn through_transport(url: &str) -> bool {
    host_of(url).is_some_and(|h| route(&h) != Route::Direct)
}

/// Relay options for the connections outside the pool (the bunker's and
/// the wallet's relays): through the transport when Tor carries the relay,
/// directly otherwise, as they always have.
pub fn relay_options() -> nostr_sdk::prelude::RelayOptions {
    nostr_sdk::prelude::RelayOptions::default().proxy(nostr_sdk::prelude::Proxy::custom(|url| {
        if through_transport(url.as_str()) {
            crate::socks::shared()
        } else {
            None
        }
    }))
}

/// Open a TCP stream to `host:port` through Tor, on `host`'s own circuit.
/// Tor resolves the name, so nothing is looked up locally.
pub async fn connect(host: &str, port: u16) -> std::io::Result<tokio::net::TcpStream> {
    let Some(proxy) = proxy() else {
        return Err(std::io::Error::other("Tor isn't set up (TOR_SOCKS)"));
    };
    let user = isolation_user(host);
    let stream =
        tokio_socks::tcp::Socks5Stream::connect_with_password(proxy, (host, port), &user, "x")
            .await
            .map_err(std::io::Error::other)?;
    Ok(stream.into_inner())
}

/// The SOCKS username that gives `host` its own circuit.
fn isolation_user(host: &str) -> String {
    // SOCKS5 usernames are at most 255 bytes; hosts are at most 253.
    let mut user = format!("h-{}", host.trim_end_matches('.').to_ascii_lowercase());
    user.truncate(255);
    user
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proxy_setting_reads_the_forms_people_use() {
        assert_eq!(
            parse_proxy("socks5h://tor:9050").as_deref(),
            Some("tor:9050")
        );
        assert_eq!(
            parse_proxy("127.0.0.1:9050").as_deref(),
            Some("127.0.0.1:9050")
        );
        assert_eq!(
            parse_proxy(" socks5://[::1]:9050/ ").as_deref(),
            Some("[::1]:9050")
        );
        assert_eq!(parse_proxy("tor"), None);
        assert_eq!(parse_proxy("socks5h://u:p@tor:9050"), None);
    }

    #[test]
    fn each_mode_routes_as_designed() {
        use PrivacyMode::*;
        let r = route_with;
        // Without Tor every mode is inert, and .onion can't be reached.
        assert_eq!(r("relay.damus.io", false, Strict), Route::Direct);
        assert_eq!(r("abc.onion", false, Off), Route::Refuse);
        // .onion always goes through Tor.
        assert_eq!(r("abc.onion", true, Off), Route::Tor);
        assert_eq!(r("relay.damus.io", true, Off), Route::Direct);
        assert_eq!(r("relay.damus.io", true, Balanced), Route::TorThenDirect);
        assert_eq!(r("relay.damus.io", true, Strict), Route::Tor);
        // Your own network never goes through Tor.
        for local in [
            "relay",
            "localhost",
            "127.0.0.1",
            "192.168.1.5",
            "nas.local",
            "[::1]",
        ] {
            assert_eq!(r(local, true, Strict), Route::Direct, "{local}");
        }
    }

    #[test]
    fn each_host_gets_its_own_circuit() {
        assert_eq!(isolation_user("Relay.Damus.io."), "h-relay.damus.io");
        assert_ne!(isolation_user("a.example"), isolation_user("b.example"));
        assert!(isolation_user(&"x".repeat(300)).len() <= 255);
    }
}
