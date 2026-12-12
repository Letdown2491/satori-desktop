//! NIP-22 generic comments (kind 1111) — port of `src/data/comments.ts` +
//! `src/nostr/nip22.ts` (tag grammar slice).
//!
//! Uppercase = root reference, lowercase = parent reference:
//! `E`/`e` event ids, `A`/`a` addresses (`kind:pubkey:d`), `I`/`i` external
//! identifiers, `K`/`k` kinds, `P`/`p` authors.

use nostr::prelude::*;

/// A root/parent reference.
#[derive(Debug, Clone, PartialEq)]
pub enum Ref {
    Event(EventId),
    Address {
        kind: u16,
        author: PublicKey,
        d: String,
    },
    Url(String),
}

impl Ref {
    pub fn from_tag(letter: char, value: &str) -> Option<Ref> {
        match letter {
            'e' | 'E' => Some(Ref::Event(EventId::from_hex(value).ok()?)),
            'a' | 'A' => {
                let (kind, rest) = value.split_once(':')?;
                let (author, d) = rest.split_once(':')?;
                Some(Ref::Address {
                    kind: kind.parse().ok()?,
                    author: PublicKey::from_hex(author).ok()?,
                    d: d.to_string(),
                })
            }
            'i' | 'I' => Some(Ref::Url(value.to_string())),
            _ => None,
        }
    }

    pub fn tag_letter(&self, root: bool) -> char {
        match self {
            Ref::Event(_) => {
                if root {
                    'E'
                } else {
                    'e'
                }
            }
            Ref::Address { .. } => {
                if root {
                    'A'
                } else {
                    'a'
                }
            }
            Ref::Url(_) => {
                if root {
                    'I'
                } else {
                    'i'
                }
            }
        }
    }

    pub fn value(&self) -> String {
        match self {
            Ref::Event(id) => id.to_string(),
            Ref::Address { kind, author, d } => format!("{kind}:{author}:{d}"),
            Ref::Url(u) => u.clone(),
        }
    }

    /// Parse a coordinate ("kind:author:d") — the parent-key inverse of
    /// [`Ref::value`]: notifications key addressable parents by their
    /// coordinate (an address has no event id to resolve).
    pub fn from_coordinate(s: &str) -> Option<Ref> {
        Self::from_tag('a', s)
    }
}

/// The root/parent references a comment carries.
#[derive(Debug, Clone, Default)]
pub struct CommentRefs {
    pub root: Option<Ref>,
    pub parent: Option<Ref>,
    pub root_kind: Option<u16>,
    pub parent_kind: Option<u16>,
    pub root_author: Option<PublicKey>,
    pub parent_author: Option<PublicKey>,
}

/// What an event answers: a comment's parent (NIP-22), or a note's
/// (NIP-10). One rule for threads, counts and the way up.
pub fn parent_ref(ev: &Event) -> Option<Ref> {
    let parent = match u16::from(ev.kind) {
        1111 => parse_refs(ev).parent,
        // An article's `e` tags are references, not a parent.
        30000..40000 => None,
        _ => {
            let (id, _) = crate::nip::nip10::reply_parent(ev)?;
            Ref::from_tag('e', &id)
        }
    };
    parent.filter(|r| *r != Ref::Event(ev.id))
}

/// Parse a comment's refs (single-letter tags; lowercase = parent). A
/// post that can be edited may be named by address and by the version at
/// hand: the address wins, since the version may be gone. Except where
/// `k` says the parent is a comment, which has no address.
pub fn parse_refs(ev: &Event) -> CommentRefs {
    let mut refs = CommentRefs::default();
    let mut parent_event = None;
    for tag in ev.tags.clone().to_vec() {
        let parts = tag.as_slice();
        let Some(first) = parts.first() else { continue };
        let mut chars = first.chars();
        let (Some(letter), None) = (chars.next(), chars.next()) else {
            continue; // exactly one letter
        };
        let Some(value) = parts.get(1) else { continue };
        match letter {
            'e' | 'E' | 'a' | 'A' | 'i' | 'I' => {
                if let Some(r) = Ref::from_tag(letter, value) {
                    if letter == 'e' {
                        parent_event = Some(r.clone());
                    }
                    let slot = if letter.is_lowercase() {
                        &mut refs.parent
                    } else {
                        &mut refs.root
                    };
                    let address = matches!(slot, Some(Ref::Address { .. }));
                    if !address || matches!(r, Ref::Address { .. }) {
                        *slot = Some(r);
                    }
                }
            }
            'k' => refs.parent_kind = value.parse().ok(),
            'K' => refs.root_kind = value.parse().ok(),
            'p' => refs.parent_author = PublicKey::from_hex(value).ok(),
            'P' => refs.root_author = PublicKey::from_hex(value).ok(),
            _ => {}
        }
    }
    if refs.parent_kind == Some(1111) && parent_event.is_some() {
        refs.parent = parent_event;
    }
    refs
}

/// What a comment thread hangs on.
#[derive(Debug, Clone)]
pub enum CommentTarget {
    /// An immutable event root (e.g. highlights).
    Event {
        id: EventId,
        kind: u16,
        author: PublicKey,
    },
    /// An addressable root (articles, wikis) — stable across edits.
    Address {
        kind: u16,
        author: PublicKey,
        d: String,
    },
}

impl CommentTarget {
    pub fn for_event(ev: &Event) -> CommentTarget {
        let kind = u16::from(ev.kind);
        // NIP-68/71: pictures (20), videos (21/22) are parameterized
        // replaceable — when a d tag is present their address survives
        // edits and other clients hang comment threads off the a-tag
        // address, so the address is the correct target.
        let parameterized = matches!(kind, 20..=22)
            && ev
                .tags
                .iter()
                .any(|t| t.as_slice().first().map(String::as_str) == Some("d"));
        if (kind >= 30000 && kind != 9802) || parameterized {
            // Addressable: prefer the address (survives edits).
            let d = ev
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some("d"))
                .and_then(|t| t.as_slice().get(1).cloned())
                .unwrap_or_default();
            CommentTarget::Address {
                kind,
                author: ev.pubkey,
                d,
            }
        } else {
            CommentTarget::Event {
                id: ev.id,
                kind,
                author: ev.pubkey,
            }
        }
    }

    /// The a-tag coordinate for the Address arm — `Ref::value`'s grammar,
    /// one home (the counts fetch and the tally both key off it; audit
    /// duplication: the format! used to be hand-rolled in two places).
    /// None for the Event arm (an event root has no coordinate).
    pub fn address_string(&self) -> Option<String> {
        match self {
            CommentTarget::Address { kind, author, d } => Some(
                Ref::Address {
                    kind: *kind,
                    author: *author,
                    d: d.clone(),
                }
                .value(),
            ),
            CommentTarget::Event { .. } => None,
        }
    }

    /// Root tags for a top-level comment (parent == root).
    pub fn root_tags(&self) -> Vec<Tag> {
        match self {
            CommentTarget::Event { id, kind, author } => vec![
                Tag::custom("E", [id.to_string()]),
                Tag::custom("e", [id.to_string()]),
                Tag::custom("K", [kind.to_string()]),
                Tag::custom("k", [kind.to_string()]),
                Tag::custom("P", [author.to_string()]),
                Tag::custom("p", [author.to_string()]),
            ],
            CommentTarget::Address { kind, author, d } => {
                let addr = CommentTarget::Address {
                    kind: *kind,
                    author: *author,
                    d: d.clone(),
                };
                let value = match &addr {
                    CommentTarget::Address { .. } => Ref::Address {
                        kind: *kind,
                        author: *author,
                        d: d.clone(),
                    }
                    .value(),
                    _ => unreachable!(),
                };
                vec![
                    Tag::custom("A", [value.clone()]),
                    Tag::custom("a", [value]),
                    Tag::custom("K", [kind.to_string()]),
                    Tag::custom("k", [kind.to_string()]),
                    Tag::custom("P", [author.to_string()]),
                    Tag::custom("p", [author.to_string()]),
                ]
            }
        }
    }
}

/// Tags for a comment on `parent_comment`. On a post that isn't itself a
/// comment, that post is root and parent both (#102: it used to be named
/// as a comment, so other apps, and the article page, missed ours).
/// Otherwise a reply to another comment: the ROOT preserved from the
/// parent (NIP-22 — a comment-on-comment keeps the thread's original
/// root, uppercase E/A + K + P riding along; rebuilding the root from the
/// parent comment itself would make every nested reply its own thread and
/// break cross-client placement). The passed target is the FALLBACK for a
/// parent that carries no parseable root (a top-level comment's parent is
/// the content itself, whose refs are the target).
pub fn reply_tags(parent_comment: &Event, fallback_root: &CommentTarget) -> Vec<Tag> {
    if u16::from(parent_comment.kind) != 1111 {
        return CommentTarget::for_event(parent_comment).root_tags();
    }
    let refs = parse_refs(parent_comment);
    let mut tags: Vec<Tag> = match &refs.root {
        Some(root) => {
            let letter = root.tag_letter(true);
            let mut t = vec![Tag::custom(letter.to_string(), [root.value()])];
            if let Some(k) = refs.root_kind {
                t.push(Tag::custom("K", [k.to_string()]));
            }
            if let Some(a) = refs.root_author {
                t.push(Tag::custom("P", [a.to_string()]));
            }
            t
        }
        None => root_tags_of(fallback_root),
    };
    // Parent = the comment itself.
    tags.push(Tag::custom("e", [parent_comment.id.to_string()]));
    tags.push(Tag::custom("k", ["1111".to_string()]));
    tags.push(Tag::custom("p", [parent_comment.pubkey.to_string()]));
    tags
}

fn root_tags_of(root: &CommentTarget) -> Vec<Tag> {
    root.root_tags()
        .into_iter()
        .filter(|t| {
            let first = t.as_slice().first().map(String::as_str).unwrap_or("");
            // Keep only the uppercase (root) halves; reply_tags appends parent.
            first
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{keys, sign};

    /// NIP-22 root preservation (#32's cross-client threading gap): a
    /// reply to a comment must carry the ORIGINAL thread's root tags —
    /// rebuilding the root from the parent comment itself would make
    /// every nested reply its own thread.
    #[test]
    fn reply_to_comment_preserves_root() {
        let author = keys();
        let replier = keys();
        // The article root, addressed (kind:pubkey:d).
        let d = "my-article";
        let target = CommentTarget::Address {
            kind: 30023,
            author: author.public_key(),
            d: d.to_string(),
        };
        // A top-level comment on it (root_tags carries A + a + K + k + P + p).
        let top = sign(
            &author,
            Kind::Custom(1111),
            Tags::from_list(target.root_tags()),
            "top-level comment",
        );
        // A reply to THAT comment: the fallback target is wrong on purpose
        // (the composer's for_event(parent) names the parent comment) —
        // the preservation must win.
        let nested_parent = sign(
            &replier,
            Kind::Custom(1111),
            Tags::from_list(reply_tags(&top, &CommentTarget::for_event(&top))),
            "nested reply",
        );
        let tags = reply_tags(&nested_parent, &CommentTarget::for_event(&nested_parent));
        let refs = parse_refs(&sign(
            &replier,
            Kind::Custom(1111),
            Tags::from_list(tags),
            "depth two",
        ));
        match refs.root {
            Some(Ref::Address { kind, d: got, .. }) => {
                assert_eq!(kind, 30023);
                assert_eq!(got, d, "root is still the ARTICLE, not the parent comment");
            }
            other => panic!("address root preserved, got {other:?}"),
        }
        // The parent ref is the comment replied to.
        assert_eq!(refs.parent, Some(Ref::Event(nested_parent.id)));
    }

    /// NIP-68: pictures (kind 20) are parameterized replaceable — with a
    /// d tag the comment target is the ADDRESS (other clients hang
    /// threads off the a-tag), not the event id.
    #[test]
    fn picture_with_d_targets_the_address() {
        let author = keys();
        let mut t = Tags::new();
        t.push(Tag::custom("d", ["im-the-d"]));
        let pic = sign(&author, Kind::Custom(20), t, "caption");
        match CommentTarget::for_event(&pic) {
            CommentTarget::Address { kind, d, .. } => {
                assert_eq!(kind, 20);
                assert_eq!(d, "im-the-d");
            }
            other => panic!("addressable picture target, got {other:?}"),
        }
        // A d-tag-less (nonconformant) picture falls back to the event id.
        let pic = sign(&author, Kind::Custom(20), Tags::new(), "caption");
        assert!(matches!(
            CommentTarget::for_event(&pic),
            CommentTarget::Event { kind: 20, .. }
        ));
    }

    /// Fixture gate (D59): a published NIP-22 comment on a long-form
    /// article the way Amethyst and habla render/reply to them — the root
    /// rides uppercase A (the article's ADDRESS, kind:pubkey:d) + K + P,
    /// the parent (the article itself for a top-level comment) lowercase
    /// a/k/p, body plain markdown. Its refs must parse back to the article.
    #[test]
    fn an_article_comment_names_the_article() {
        // A published article: 30023:pubkey:slug (the d tag is the thread
        // address the reader builds its target from).
        let article_d = "why-my-relay-set-doesnt-overlap-with-yours";
        let article = sign(
            &keys(),
            Kind::Custom(30023),
            {
                let mut t = Tags::new();
                t.push(Tag::custom("d", [article_d]));
                t.push(Tag::custom("title", ["Why relay sets diverge"]));
                t
            },
            "# Why relay sets diverge\n\nYour replies were silent for me.",
        );
        let target = CommentTarget::for_event(&article);
        let CommentTarget::Address { kind, d, .. } = &target else {
            panic!("article target is the address");
        };
        assert_eq!((*kind, d.as_str()), (30023, article_d));

        // The published comment (Amethyst's tag order: root A/K/P, parent
        // a/k/p — NIP-22 §Grammar). Ids are real-shaped hex.
        let commenter = keys();
        let comment = sign(
            &commenter,
            Kind::Custom(1111),
            Tags::from_list(target.root_tags()),
            "Great write-up — this is exactly why my replies vanished.",
        );
        let refs = parse_refs(&comment);
        match refs.root {
            Some(Ref::Address { kind: 30023, d, .. }) => assert_eq!(d, article_d),
            other => panic!("address root parsed, got {other:?}"),
        }
        // Top-level: the parent reference is the article too (parent ==
        // root; only nested replies lower the parent to a comment id).
        assert_eq!(
            refs.parent,
            Some(Ref::Address {
                kind: 30023,
                author: article.pubkey,
                d: article_d.to_string()
            })
        );

        // …and a comment on a DIFFERENT article does not.
        let other = sign(
            &commenter,
            Kind::Custom(1111),
            Tags::from_list(
                CommentTarget::Address {
                    kind: 30023,
                    author: article.pubkey,
                    d: "another-slug".into(),
                }
                .root_tags(),
            ),
            "on a different article",
        );
        assert_ne!(parse_refs(&other).parent, parse_refs(&comment).parent);
    }

    /// A comment on a post names it as root and parent both; one on a
    /// comment keeps the root and names the comment.
    #[test]
    fn reply_tags_name_the_right_parent() {
        let post = |kind: u16, d: Option<&str>| {
            let tags: Tags = d.map(|d| Tag::custom("d", [d])).into_iter().collect();
            sign(&keys(), Kind::from_u16(kind), tags, "post")
        };
        for (ev, letter) in [
            (post(20, None), 'e'),
            (post(22, None), 'e'),
            (post(1068, None), 'e'),
            (post(9802, None), 'e'),
            (post(20, Some("pic")), 'a'),
            (post(30023, Some("text")), 'a'),
        ] {
            let target = CommentTarget::for_event(&ev);
            let value = target.address_string().unwrap_or(ev.id.to_hex());
            let named = Ref::from_tag(letter, &value);
            let tags = reply_tags(&ev, &target);
            let top = sign(&keys(), Kind::Custom(1111), Tags::from_list(tags), "top");
            let refs = parse_refs(&top);
            assert_eq!((&refs.root, &refs.parent), (&named, &named));
            assert_eq!(refs.parent_kind, Some(u16::from(ev.kind)));

            let tags = reply_tags(&top, &CommentTarget::for_event(&top));
            let under = sign(&keys(), Kind::Custom(1111), Tags::from_list(tags), "under");
            let refs = parse_refs(&under);
            assert_eq!(refs.root, named);
            assert_eq!(refs.parent, Some(Ref::Event(top.id)));
            assert_eq!(refs.parent_kind, Some(1111));
        }
    }

    /// Address and version both named: the address is the parent, in
    /// either order, unless `k` says the parent is a comment.
    #[test]
    fn an_address_wins_over_the_version_at_hand() {
        let author = keys().public_key();
        let address = format!("30023:{}:post", author.to_hex());
        let version = "a".repeat(64);
        let parent = |tags: Vec<(&str, &str)>| {
            let tags: Tags = tags.into_iter().map(|(n, v)| Tag::custom(n, [v])).collect();
            parse_refs(&sign(&keys(), Kind::Custom(1111), tags, "c")).parent
        };
        let (a, e) = (("a", address.as_str()), ("e", version.as_str()));
        let by_address = Ref::from_tag('a', &address);
        let by_id = Ref::from_tag('e', &version);
        assert_eq!(parent(vec![a, e, ("k", "30023")]), by_address);
        assert_eq!(parent(vec![e, a]), by_address);
        assert_eq!(parent(vec![a, e, ("k", "1111")]), by_id);
    }

    #[test]
    fn coordinate_round_trips_through_value() {
        // The notifications' parent key: a Ref::Address's value() re-parses
        // to the same address (from_coordinate is from_tag('a')).
        let r = Ref::Address {
            kind: 30023,
            author: Keys::generate().public_key(),
            d: "some-slug".into(),
        };
        let parsed = Ref::from_coordinate(&r.value()).expect("coordinate parses");
        assert_eq!(parsed, r.clone());
        // And junk coordinates refuse.
        assert!(Ref::from_coordinate("not-a-coord").is_none());
        assert!(Ref::from_coordinate("1:notahex:d").is_none());
    }
}
