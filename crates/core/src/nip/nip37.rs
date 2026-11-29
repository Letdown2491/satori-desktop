//! NIP-37 draft wraps (D127): kind 31234, one event per draft, `d` = the
//! draft's random id, `k` = the draft's kind, content = the unsigned draft
//! event nip44-encrypted to self. Blank content means deleted.
//!
//! The one-wrap-per-draft model follows Dark Wisp's `nostr/Nip37.kt`
//! (barrydeen/dark-wisp-android). Its wraps differ from the spec in ways
//! this module accepts: a delete is an ENCRYPTED empty string, the inner
//! event has no id, and an imeta may hold only a url and an alt.
//!
//! [`Form`] is what the composer can hold. [`Inner::form`] succeeds only
//! when every tag has a place in it, so an edit never drops part of a
//! draft another app wrote. Anything else stays read-only.

use nostr::prelude::*;

use super::comment::Ref;

/// The draft wrap.
pub const KIND: u16 = 31234;
/// The private relay list (NIP-37): where draft wraps are kept.
pub const RELAYS_KIND: u16 = 10013;

const NOTE: u16 = 1;
const PICTURE: u16 = 20;
const SHORT_VIDEO: u16 = 22;
const POLL: u16 = 1068;
const COMMENT: u16 = 1111;
const ARTICLE: u16 = 30023;

/// A fresh draft id. Truly random: a collision would overwrite a draft.
pub fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// The event inside a wrap. Unsigned, and only as complete as its author
/// left it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Inner {
    pub kind: u16,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<Vec<String>>,
}

/// A decrypted wrap.
#[derive(Debug, Clone, PartialEq)]
pub enum Opened {
    /// Dark Wisp's delete: an encrypted empty string.
    Deleted,
    Draft(Inner),
}

/// Read a wrap's decrypted content. `k` is the wrap's own kind tag, the
/// fallback for an inner event without one. `None` means unreadable, which
/// is never the same as deleted.
pub fn open(plain: &str, k: Option<u16>, me: &PublicKey) -> Option<Opened> {
    if plain.trim().is_empty() {
        return Some(Opened::Deleted);
    }
    let v: serde_json::Value = serde_json::from_str(plain).ok()?;
    let obj = v.as_object()?;
    // Somebody else's event is not ours to edit and publish.
    if let Some(author) = obj.get("pubkey")
        && author.as_str() != Some(me.to_hex().as_str())
    {
        return None;
    }
    let kind = match obj.get("kind") {
        Some(kind) => u16::try_from(kind.as_u64()?).ok()?,
        None => k?,
    };
    let content = match obj.get("content") {
        Some(content) => content.as_str()?.to_string(),
        None => String::new(),
    };
    let tags = match obj.get("tags") {
        Some(tags) => serde_json::from_value(tags.clone()).ok()?,
        None => Vec::new(),
    };
    Some(Opened::Draft(Inner {
        kind,
        content,
        tags,
    }))
}

/// Which composer tab a draft belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shape {
    #[default]
    Note,
    /// A NIP-22 reply: the Note tab, replying to anything but a kind 1.
    Comment,
    Photo,
    Video,
    Poll,
    Article,
}

/// Everything the composer holds, whichever tab is up. Fields a shape has
/// no use for stay empty.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Form {
    pub shape: Shape,
    /// The body, caption, question or article text, as typed.
    pub text: String,
    pub title: String,
    pub summary: String,
    pub image: String,
    pub topics: Vec<String>,
    /// An article's `d`: keeping it means publishing replaces the same
    /// article instead of adding another.
    pub identifier: String,
    pub options: Vec<String>,
    pub multi: bool,
    pub mentions: Vec<PublicKey>,
    /// Uploaded media, whole `imeta` tags.
    pub imetas: Vec<Vec<String>>,
    /// The reply and quote tags, verbatim (not the `p` tags: those are
    /// `mentions`).
    pub context: Vec<Vec<String>>,
}

impl Form {
    /// Nothing worth saving. A reply's context alone is not a draft.
    pub fn is_blank(&self) -> bool {
        [&self.text, &self.title, &self.summary, &self.image]
            .into_iter()
            .chain(&self.topics)
            .chain(&self.options)
            .all(|s| s.trim().is_empty())
            && self.imetas.is_empty()
    }

    /// The post this replies to.
    pub fn reply(&self) -> Option<Ref> {
        match self.shape {
            Shape::Note => {
                let e = |marker: &str| {
                    self.context.iter().find(|t| {
                        tag_name(t) == "e" && t.get(3).map(String::as_str) == Some(marker)
                    })
                };
                // A lone root marker is a reply to the root itself.
                let parent = e("reply").or_else(|| e("root")).or_else(|| {
                    // Unmarked tags (NIP-10's old form): the last one.
                    self.context.iter().rfind(|t| tag_name(t) == "e")
                })?;
                Ref::from_tag('e', parent.get(1)?)
            }
            Shape::Comment => self
                .context
                .iter()
                .find(|t| tag_name(t) == "e")
                .or_else(|| self.context.iter().find(|t| tag_name(t) == "a"))
                .and_then(|t| Ref::from_tag(tag_name(t).chars().next()?, t.get(1)?)),
            _ => None,
        }
    }

    /// The quoted note.
    pub fn quote(&self) -> Option<EventId> {
        let q = self.context.iter().find(|t| tag_name(t) == "q")?;
        EventId::from_hex(q.get(1)?).ok()
    }

    /// The draft event. Tags that only exist at publish time (a poll's
    /// option ids and relays, an article's date, a derived title) are left
    /// for the publish builders.
    pub fn inner(&self) -> Inner {
        let mut tags: Vec<Vec<String>> = Vec::new();
        let mut put = |name: &str, value: &str| {
            if !value.is_empty() {
                tags.push(vec![name.to_string(), value.to_string()]);
            }
        };
        let kind = match self.shape {
            Shape::Note => NOTE,
            Shape::Comment => COMMENT,
            Shape::Photo => PICTURE,
            Shape::Video => SHORT_VIDEO,
            Shape::Poll => POLL,
            Shape::Article => ARTICLE,
        };
        match self.shape {
            Shape::Photo | Shape::Video => put("title", &self.title),
            Shape::Article => {
                put("d", &self.identifier);
                put("title", &self.title);
                put("summary", &self.summary);
                put("image", &self.image);
                for t in &self.topics {
                    put("t", t);
                }
            }
            Shape::Poll => {
                for (n, label) in self.options.iter().enumerate() {
                    // A blank option is kept: it is a row in the form.
                    tags.push(vec!["option".into(), n.to_string(), label.clone()]);
                }
                let polltype = if self.multi {
                    "multiplechoice"
                } else {
                    "singlechoice"
                };
                tags.push(vec!["polltype".into(), polltype.into()]);
            }
            Shape::Note | Shape::Comment => {}
        }
        // Only what the shape's publish builder sends.
        if !matches!(self.shape, Shape::Poll | Shape::Article) {
            tags.extend(self.imetas.iter().cloned());
        }
        let mut content = self.text.clone();
        if matches!(self.shape, Shape::Note | Shape::Comment) {
            tags.extend(self.context.iter().cloned());
            if let Some(suffix) = self.quote().and_then(quote_suffix) {
                content.push_str(&suffix);
            }
            for url in self.imetas.iter().filter_map(|m| imeta_url(m)) {
                if !content.contains(url) {
                    content.push_str("\n\n");
                    content.push_str(url);
                }
            }
        }
        if matches!(self.shape, Shape::Note | Shape::Comment) {
            for pk in &self.mentions {
                tags.push(vec!["p".into(), pk.to_hex()]);
            }
        }
        Inner {
            kind,
            content,
            tags,
        }
    }
}

impl Inner {
    /// The plaintext a wrap encrypts: the whole unsigned event.
    pub fn plaintext(&self, me: PublicKey, at: u64) -> Option<String> {
        let tags = self
            .tags
            .iter()
            .map(Tag::parse)
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        let mut unsigned = UnsignedEvent::new(
            me,
            Timestamp::from(at),
            Kind::from_u16(self.kind),
            tags,
            self.content.clone(),
        );
        unsigned.ensure_id();
        serde_json::to_string(&unsigned).ok()
    }

    /// The first `title` tag, for lists and the read-only view.
    pub fn title(&self) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| tag_name(t) == "title")?
            .get(1)
            .map(String::as_str)
            .filter(|t| !t.trim().is_empty())
    }

    /// As composer fields, or why it can't be edited without losing
    /// something.
    pub fn form(&self) -> Result<Form, String> {
        let shape = match self.kind {
            NOTE => Shape::Note,
            COMMENT => Shape::Comment,
            PICTURE => Shape::Photo,
            SHORT_VIDEO => Shape::Video,
            POLL => Shape::Poll,
            ARTICLE => Shape::Article,
            kind => return Err(format!("Satori can't write kind {kind} posts")),
        };
        let mut form = Form {
            shape,
            ..Form::default()
        };
        let mut polltype = None;
        let is_note = matches!(shape, Shape::Note | Shape::Comment);
        for tag in &self.tags {
            let name = tag_name(tag);
            let value = tag.get(1).map(String::as_str).unwrap_or("");
            let pair = tag.len() == 2;
            let held = match (shape, name) {
                // Which app wrote it: not part of the post.
                (_, "client") => true,
                (Shape::Poll, "option") => {
                    form.options.push(tag.get(2).cloned().unwrap_or_default());
                    tag.len() == 3
                }
                (Shape::Poll, "polltype") => {
                    form.multi = value == "multiplechoice";
                    pair && matches!(value, "singlechoice" | "multiplechoice")
                        && polltype.replace(()).is_none()
                }
                (Shape::Poll, _) => false,
                (Shape::Article, "imeta") => false,
                (_, "imeta") => {
                    form.imetas.push(tag.clone());
                    imeta_url(tag).is_some()
                }
                (Shape::Note | Shape::Comment, "p") => match PublicKey::from_hex(value) {
                    Ok(pk) => {
                        // Not an event id in the wrong tag, which 0.14
                        // replies carry.
                        let is_event = self
                            .tags
                            .iter()
                            .any(|t| tag_name(t) == "e" && t.get(1) == tag.get(1));
                        if !is_event && !form.mentions.contains(&pk) {
                            form.mentions.push(pk);
                        }
                        true
                    }
                    Err(_) => false,
                },
                (Shape::Photo | Shape::Video | Shape::Article, "title") => {
                    pair && set_once(&mut form.title, value)
                }
                // The picture builder derives these from the imetas.
                (Shape::Photo, "x" | "m") => {
                    let entry = format!("{name} {value}");
                    pair && self
                        .tags
                        .iter()
                        .any(|t| tag_name(t) == "imeta" && t.contains(&entry))
                }
                (Shape::Article, "d") => pair && set_once(&mut form.identifier, value),
                (Shape::Article, "summary") => pair && set_once(&mut form.summary, value),
                (Shape::Article, "image") => pair && set_once(&mut form.image, value),
                (Shape::Article, "t") => {
                    form.topics.push(value.to_string());
                    // One field holds them all, split at the commas.
                    pair && !value.is_empty()
                        && !value.contains(',')
                        && !value.starts_with('#')
                        && value.trim() == value
                }
                (Shape::Note, "e") => {
                    form.context.push(tag.clone());
                    // A "mention" marker has no place in the composer.
                    EventId::from_hex(value).is_ok()
                        && matches!(
                            tag.get(3).map(String::as_str),
                            None | Some("" | "root" | "reply")
                        )
                }
                (Shape::Note, "q") => {
                    let first = form.quote().is_none();
                    form.context.push(tag.clone());
                    first && EventId::from_hex(value).is_ok()
                }
                (Shape::Comment, "E" | "e" | "A" | "a") => {
                    form.context.push(tag.clone());
                    Ref::from_tag(name.chars().next().unwrap_or('e'), value).is_some()
                }
                (Shape::Comment, "K" | "k" | "P") => {
                    form.context.push(tag.clone());
                    true
                }
                _ => false,
            };
            if !held {
                return Err(format!("it has a \"{name}\" tag Satori can't edit"));
            }
        }
        if shape == Shape::Comment && form.reply().is_none() {
            return Err("it doesn't say which post it replies to".into());
        }
        form.text = self.content.clone();
        if is_note {
            // Undo what `Form::inner` appends, last first.
            for url in form.imetas.iter().rev().filter_map(|m| imeta_url(m)) {
                if let Some(rest) = form
                    .text
                    .strip_suffix(url)
                    .and_then(|t| t.strip_suffix("\n\n"))
                    && !rest.contains(url)
                {
                    form.text = rest.to_string();
                }
            }
            if let Some(suffix) = form.quote().and_then(quote_suffix)
                && let Some(rest) = form.text.strip_suffix(&suffix)
            {
                form.text = rest.to_string();
            }
        }
        // The proof: saving it untouched writes the same text. A quote
        // placed mid-text ends up here, since it would be added twice.
        if form.inner().content != self.content {
            return Err("its text is laid out in a way Satori can't keep".into());
        }
        Ok(form)
    }
}

fn tag_name(tag: &[String]) -> &str {
    tag.first().map(String::as_str).unwrap_or("")
}

fn imeta_url(tag: &[String]) -> Option<&str> {
    tag.iter()
        .skip(1)
        .find_map(|v| v.strip_prefix("url "))
        .filter(|u| !u.is_empty())
}

/// What a quote adds to the end of a note's text.
fn quote_suffix(id: EventId) -> Option<String> {
    Some(format!("\n\nnostr:{}", id.to_bech32().ok()?))
}

/// Fill an empty field. A repeated tag has nowhere to go.
fn set_once(field: &mut String, value: &str) -> bool {
    let free = field.is_empty();
    if free {
        *field = value.to_string();
    }
    free
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::keys;

    fn tag(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    fn inner(kind: u16, content: &str, tags: &[&[&str]]) -> Inner {
        Inner {
            kind,
            content: content.into(),
            tags: tags.iter().map(|t| tag(t)).collect(),
        }
    }

    /// Through the JSON a wrap carries, and back into the composer.
    fn round_trip(form: &Form) {
        let me = keys().public_key();
        let plain = form.inner().plaintext(me, 7).unwrap();
        let json: serde_json::Value = serde_json::from_str(&plain).unwrap();
        assert!(json.get("id").is_some() && json.get("sig").is_none());
        let Some(Opened::Draft(back)) = open(&plain, None, &me) else {
            panic!("unreadable: {plain}");
        };
        assert_eq!(&back.form().unwrap(), form);
    }

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn every_shape_round_trips() {
        let who = keys().public_key();
        let img = tag(&["imeta", "url https://x.test/a.jpg", "m image/jpeg"]);
        let img2 = tag(&["imeta", "url https://x.test/a.jpg.webp", "alt two"]);
        let base = Form {
            text: "  as typed\n".into(),
            mentions: vec![who],
            imetas: vec![img.clone(), img2.clone()],
            ..Form::default()
        };
        round_trip(&base);
        // One url inside the other, in both orders.
        round_trip(&Form {
            imetas: vec![img2, img.clone()],
            ..base.clone()
        });
        // Attachment only, and a url the author typed mid-text.
        round_trip(&Form {
            text: String::new(),
            ..base.clone()
        });
        round_trip(&Form {
            text: "see https://x.test/a.jpg there".into(),
            imetas: vec![img],
            ..base.clone()
        });
        // A quote inside a reply.
        let reply = Form {
            context: vec![
                tag(&["q", B, "", &who.to_hex()]),
                tag(&["e", A, "", "root"]),
                tag(&["e", B, "", "reply"]),
            ],
            ..base.clone()
        };
        round_trip(&reply);
        assert_eq!(reply.reply(), Ref::from_tag('e', B));
        assert_eq!(reply.quote(), EventId::from_hex(B).ok());
        let comment = Form {
            shape: Shape::Comment,
            context: vec![
                tag(&["A", &format!("30023:{who}:post")]),
                tag(&["K", "30023"]),
                tag(&["P", &who.to_hex()]),
                tag(&["e", A]),
                tag(&["k", "1111"]),
            ],
            ..base.clone()
        };
        round_trip(&comment);
        assert_eq!(comment.reply(), Ref::from_tag('e', A));
        for shape in [Shape::Photo, Shape::Video] {
            for title in ["", "A title"] {
                round_trip(&Form {
                    shape,
                    title: title.into(),
                    mentions: Vec::new(),
                    ..base.clone()
                });
            }
        }
        // Half-filled forms too.
        for question in ["", "Which?"] {
            round_trip(&Form {
                shape: Shape::Poll,
                text: question.into(),
                options: vec!["one".into(), String::new()],
                multi: !question.is_empty(),
                ..Form::default()
            });
        }
        round_trip(&Form {
            shape: Shape::Article,
            title: "Only a title".into(),
            ..Form::default()
        });
        round_trip(&Form {
            shape: Shape::Article,
            title: "T".into(),
            summary: "S".into(),
            image: "https://x.test/c.jpg".into(),
            topics: vec!["nostr".into(), "open source".into()],
            identifier: "my-post".into(),
            text: base.text,
            ..Form::default()
        });
    }

    #[test]
    fn reads_dark_wisp_drafts() {
        let me = keys().public_key();
        // saveDraft: no id, alt-only imeta, the url already in the text.
        let plain = serde_json::json!({
            "kind": 1,
            "pubkey": me.to_hex(),
            "created_at": 7,
            "tags": [
                ["e", A, "wss://r.test", "root"],
                ["p", B],
                ["imeta", "url https://x.test/a.jpg", "alt a cat"],
            ],
            "content": "hi https://x.test/a.jpg",
        })
        .to_string();
        let Some(Opened::Draft(draft)) = open(&plain, Some(1), &me) else {
            panic!("unreadable");
        };
        let form = draft.form().unwrap();
        assert_eq!(form.text, "hi https://x.test/a.jpg");
        assert_eq!(form.reply(), Ref::from_tag('e', A));
        // An encrypted empty string is its delete.
        assert_eq!(open("", Some(1), &me), Some(Opened::Deleted));
    }

    #[test]
    fn unreadable_is_not_deleted() {
        let me = keys().public_key();
        assert_eq!(open("not json", Some(1), &me), None);
        assert_eq!(open("{}", None, &me), None);
        assert_eq!(open(r#"{"kind":1,"tags":"x"}"#, None, &me), None);
        let other = format!(r#"{{"kind":1,"pubkey":"{}"}}"#, keys().public_key());
        assert_eq!(open(&other, None, &me), None);
    }

    #[test]
    fn anything_the_form_cannot_hold_is_read_only() {
        let quoted = format!(
            "before nostr:{} after",
            EventId::from_hex(A).unwrap().to_bech32().unwrap()
        );
        for draft in [
            inner(1, "x", &[&["content-warning", "nsfw"]]),
            inner(1, "x", &[&["emoji", "a", "https://x.test/a.png"]]),
            inner(1, "x", &[&["zap", A, "wss://r.test", "1"]]),
            inner(1, "x", &[&["e", A, "", "mention"]]),
            inner(1, &quoted, &[&["q", A]]),
            inner(1, "x", &[&["q", "30023:a:b"]]),
            inner(1, "x", &[&[]]),
            inner(20, "x", &[&["title", "a"], &["title", "b"]]),
            inner(20, "x", &[&["x", "not-in-any-imeta"]]),
            // The builders for these send no mentions, and articles no imeta.
            inner(20, "x", &[&["p", A]]),
            inner(30023, "x", &[&["p", A]]),
            inner(30023, "x", &[&["imeta", "url https://x.test/a.jpg"]]),
            inner(21, "x", &[]),
            inner(1068, "x", &[&["endsAt", "99"]]),
            inner(1068, "x", &[&["polltype", "ranked"]]),
            inner(
                1111,
                "x",
                &[&["I", "https://x.test"], &["i", "https://x.test"]],
            ),
            inner(1111, "x", &[]),
            inner(30023, "x", &[&["published_at", "7"]]),
            inner(30023, "x", &[&["t", "a,b"]]),
            inner(9999, "x", &[]),
        ] {
            assert!(draft.form().is_err(), "{draft:?}");
        }
        // The app's own name is not content.
        assert!(inner(1, "x", &[&["client", "Other"]]).form().is_ok());
    }

    #[test]
    fn an_event_id_in_a_p_tag_is_not_a_mention() {
        let who = keys().public_key().to_hex();
        let draft = inner(1, "x", &[&["e", &who, "", "root"], &["p", &who]]);
        assert!(draft.form().unwrap().mentions.is_empty());
    }

    #[test]
    fn context_alone_is_blank() {
        let mut form = Form {
            context: vec![tag(&["e", A, "", "root"])],
            options: vec![String::new(); 2],
            ..Form::default()
        };
        assert!(form.is_blank());
        form.imetas
            .push(tag(&["imeta", "url https://x.test/a.jpg"]));
        assert!(!form.is_blank());
        assert_ne!(new_id(), new_id());
    }
}
