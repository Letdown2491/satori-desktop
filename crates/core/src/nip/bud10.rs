//! `blossom:` links (BUD-10, #151): `blossom:<sha256>[.<ext>][?params]`.
//! The link names a file by its hash and suggests where to find it: `xs`
//! is a server that may have it, `as` someone whose media server list may
//! help, `sz` its size. Anyone can write one, so the hints are capped and
//! the bytes count only if they match the hash.

use nostr::prelude::PublicKey;

const SCHEME: &str = "blossom:";
/// The most `xs` servers and `as` authors one link can make us try.
const MAX_SERVERS: usize = 3;
const MAX_AUTHORS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlossomLink {
    /// Lowercase hex.
    pub hash: String,
    /// With its dot, lowercase; empty when the link has none.
    pub ext: String,
    /// `https://` addresses.
    pub servers: Vec<String>,
    pub authors: Vec<PublicKey>,
    pub size: Option<u64>,
}

/// Whether `text` starts like a `blossom:` link; [`parse`] says whether
/// it is one.
pub fn is_link(text: &str) -> bool {
    text.get(..SCHEME.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(SCHEME))
}

pub fn parse(link: &str) -> Option<BlossomLink> {
    if !is_link(link) {
        return None;
    }
    let rest = link[SCHEME.len()..].split('#').next()?;
    let (file, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (hash, ext) = crate::media::hash_and_ext(file)?;
    let mut out = BlossomLink {
        hash,
        ext,
        servers: Vec::new(),
        authors: Vec::new(),
        size: None,
    };
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "xs" if out.servers.len() < MAX_SERVERS => {
                let server = value.trim_end_matches('/');
                let server = if server.contains("://") {
                    server.to_string()
                } else {
                    format!("https://{server}")
                };
                if crate::media::is_safe_media_url(&server) && !out.servers.contains(&server) {
                    out.servers.push(server);
                }
            }
            "as" if out.authors.len() < MAX_AUTHORS => {
                if let Ok(pk) = PublicKey::from_hex(&value)
                    && !out.authors.contains(&pk)
                {
                    out.authors.push(pk);
                }
            }
            "sz" => out.size = value.parse().ok(),
            _ => {}
        }
    }
    Some(out)
}

/// The file's ordinary web address on the first server the link names, for
/// a browser or a player. Nothing has checked that the server has it.
pub fn web_address(link: &str) -> Option<String> {
    let link = parse(link)?;
    let server = link.servers.first()?;
    Some(format!("{server}/{}{}", link.hash, link.ext))
}

/// How a link reads where it has to be text: the start of the hash and the
/// file type.
pub fn label(link: &str) -> Option<String> {
    let link = parse(link)?;
    Some(format!("{}…{}", &link.hash[..8], link.ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "b12e0b10feaeb64f1b7b4400fc2fca8ec13972a991bf058f59bb461647af5309";
    const A: &str = "86510bd9b548cc0636e06e8154eb90d9e3afc5e5aaa7cc794812ecb88bbfb1fd";

    #[test]
    fn a_real_link_reads_whole() {
        let link = format!(
            "blossom:{H}.jpg?xs=blossom.primal.net&as={A}&sz=54749&dn=HaKiYrZWcAA_hS6.jpg&xt=urn%3Abtih%3A419f68f15b8e98c39af4a01935d3ddc499ea17c4"
        );
        let l = parse(&link).unwrap();
        assert_eq!((l.hash.as_str(), l.ext.as_str()), (H, ".jpg"));
        assert_eq!(l.servers, ["https://blossom.primal.net"]);
        assert_eq!(l.authors, [PublicKey::from_hex(A).unwrap()]);
        assert_eq!(l.size, Some(54749));
        assert_eq!(
            web_address(&link).unwrap(),
            format!("https://blossom.primal.net/{H}.jpg")
        );
        assert_eq!(label(&link).unwrap(), "b12e0b10….jpg");
    }

    #[test]
    fn a_bare_hash_is_enough() {
        let l = parse(&format!("BLOSSOM:{}", H.to_uppercase())).unwrap();
        assert_eq!((l.hash.as_str(), l.ext.as_str()), (H, ""));
        assert!(l.servers.is_empty() && l.authors.is_empty());
        assert_eq!(web_address(&format!("blossom:{H}")), None);
    }

    #[test]
    fn hints_are_capped_and_checked() {
        let l = parse(&format!(
            "blossom:{H}?xs=http://plain.example&xs=localhost&xs=10.0.0.1&xs=a.example&xs=https%3A%2F%2Fa.example%2F&xs=b.example/media&xs=c.example&xs=d.example&as=nonsense&sz=big"
        ))
        .unwrap();
        assert_eq!(
            l.servers,
            [
                "https://a.example",
                "https://b.example/media",
                "https://c.example"
            ]
        );
        assert!(l.authors.is_empty());
        assert_eq!(l.size, None);
    }

    #[test]
    fn malformed_links_are_not_links() {
        for bad in [
            String::new(),
            "blossom".into(),
            "blossom:".into(),
            "blossom:?xs=a.example".into(),
            format!("blossom:{}", &H[1..]),
            format!("blossom:{}g.jpg", &H[1..]),
            format!("blossom:{H}.j-g"),
            format!("blossom:{H}."),
            format!("blossom://{H}.jpg"),
            format!("https://a.example/{H}.jpg"),
            "blossóm:é".into(),
        ] {
            assert_eq!(parse(&bad), None, "{bad}");
        }
    }
}
