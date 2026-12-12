//! Direct messages (NIP-17), for satori-web (D155, #134). Desktop doesn't
//! show them (D138), but the core carries them so the code is shared.
//!
//! A message is a *rumor* (an unsigned kind 14 event), sealed for one
//! recipient (kind 13, signed by the sender, its content the rumor
//! encrypted with NIP-44), then gift-wrapped (kind 1059, signed by a
//! one-time key, its content the seal encrypted for the recipient). The
//! sender wraps one copy for the recipient and one for themself, so a
//! single query for wraps addressed to you finds both directions.
//!
//! **Decrypted text stays in memory.** The wraps themselves (ciphertext)
//! may sit in the store like any event; their plaintext lives only in
//! [`Mailbox`], which the session teardown clears and which belongs to one
//! account. Old NIP-04 messages (kind 4) are read but never sent.

use std::collections::{HashMap, HashSet};

use nostr::prelude::*;

pub const KIND_DM: u16 = 14;
pub const KIND_SEAL: u16 = 13;
pub const KIND_WRAP: u16 = 1059;
pub const KIND_DM_RELAYS: u16 = 10050;
pub const KIND_LEGACY: u16 = 4;

/// NIP-59 backdates seals and wraps by up to two days, so their times
/// don't reveal when a message was sent. A query for new wraps looks back
/// this far.
pub const BACKDATE_SECS: u64 = 2 * 24 * 60 * 60;

/// Why a wrap didn't open.
#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    NotAWrap,
    BadWrap,
    BadSeal,
    BadRumor,
    /// The rumor claims an author other than the seal's signer: someone
    /// tried to put words in another account's mouth.
    Forged,
}

/// Step one: check the wrap, and read the seal out of its decrypted
/// content. The seal must be a valid kind 13 event.
pub fn open_wrap(wrap: &Event, seal_json: &str) -> Result<Event, OpenError> {
    if wrap.kind != Kind::Custom(KIND_WRAP) {
        return Err(OpenError::NotAWrap);
    }
    wrap.verify().map_err(|_| OpenError::BadWrap)?;
    let seal = Event::from_json(seal_json).map_err(|_| OpenError::BadSeal)?;
    if seal.kind != Kind::Custom(KIND_SEAL) || seal.verify().is_err() || !seal.tags.is_empty() {
        return Err(OpenError::BadSeal);
    }
    Ok(seal)
}

/// Step two: read the rumor out of the seal's decrypted content. Its
/// author must be the seal's signer.
pub fn open_seal(seal: &Event, rumor_json: &str) -> Result<UnsignedEvent, OpenError> {
    let mut rumor = UnsignedEvent::from_json(rumor_json).map_err(|_| OpenError::BadRumor)?;
    if rumor.pubkey != seal.pubkey {
        return Err(OpenError::Forged);
    }
    // Nobody signs a rumor, so the id it claims proves nothing. A made-up
    // one could take the place of someone else's message in the mailbox.
    rumor.verify_id().map_err(|_| OpenError::BadRumor)?;
    rumor.ensure_id();
    Ok(rumor)
}

/// A new message to `peer`: the rumor, unsigned, with its id set. A reply
/// names the message it answers.
pub fn rumor(
    me: PublicKey,
    peer: PublicKey,
    text: &str,
    reply_to: Option<EventId>,
) -> UnsignedEvent {
    let mut tags = vec![Tag::public_key(peer)];
    if let Some(id) = reply_to {
        tags.push(Tag::event(id));
    }
    let mut r = UnsignedEvent::new(me, Timestamp::now(), Kind::Custom(KIND_DM), tags, text);
    r.ensure_id();
    r
}

/// The seal to sign: the rumor encrypted for one recipient (`ciphertext`,
/// from the signer), backdated as NIP-59 asks.
pub fn seal_unsigned(me: PublicKey, ciphertext: String) -> UnsignedEvent {
    UnsignedEvent::new(me, backdated(), Kind::Custom(KIND_SEAL), [], ciphertext)
}

/// Gift-wrap a signed seal for `receiver`, with a one-time key.
pub fn wrap(seal: &Event, receiver: PublicKey) -> Result<Event, OpenError> {
    let one_time = Keys::generate();
    let content = nip44::encrypt(
        one_time.secret_key(),
        &receiver,
        seal.as_json(),
        nip44::Version::V2,
    )
    .map_err(|_| OpenError::BadSeal)?;
    let unsigned = UnsignedEvent::new(
        one_time.public_key(),
        backdated(),
        Kind::Custom(KIND_WRAP),
        [Tag::public_key(receiver)],
        content,
    );
    one_time
        .sign_event(unsigned)
        .map_err(|_| OpenError::BadWrap)
}

/// A random time in the last two days.
fn backdated() -> Timestamp {
    let back = rand::random::<u64>() % BACKDATE_SECS;
    Timestamp::from(Timestamp::now().as_secs().saturating_sub(back))
}

/// The relays a kind 10050 lists.
pub fn dm_relays(list: &Event) -> Vec<String> {
    list.tags
        .iter()
        .filter(|t| t.as_slice().first().map(String::as_str) == Some("relay"))
        .filter_map(|t| t.content())
        .filter_map(|u| RelayUrl::parse(u).ok())
        .map(|u| u.to_string())
        .collect()
}

/// One message, decrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The rumor's id (a kind 4's own id). The same message reached through
    /// two wraps is one message.
    pub id: EventId,
    /// Who the conversation is with.
    pub peer: PublicKey,
    pub from: PublicKey,
    pub at: Timestamp,
    pub text: String,
    /// An old NIP-04 message.
    pub legacy: bool,
    /// The message this one answers, when it names one.
    pub reply_to: Option<EventId>,
}

/// A reply to a public post, sent privately (a gift-wrapped kind 1). It
/// isn't a conversation; a thread can show it under the post it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateReply {
    pub parent: EventId,
    pub rumor: UnsignedEvent,
}

/// Where a conversation shows: with people you follow or have written to,
/// or as a request from someone you haven't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    Inbox,
    Requests,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    pub peer: PublicKey,
    pub last_at: Timestamp,
    /// The newest message's text.
    pub preview: String,
    /// Whether the newest message is yours.
    pub last_is_mine: bool,
    pub bucket: Bucket,
    /// A message arrived after the conversation was last read.
    pub unread: bool,
}

/// What a wrap or kind 4 turned out to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Message(Message),
    Reply(PrivateReply),
    /// Unreadable, from a muted account, or not something Satori shows.
    /// Remembered so it isn't opened again.
    Skip,
}

/// Classify an opened rumor. `me` is the account reading.
pub fn classify(rumor: &UnsignedEvent, me: PublicKey) -> Opened {
    let id = rumor.id.expect("open_seal sets the id");
    match rumor.kind.as_u16() {
        KIND_DM => {
            let to: Vec<PublicKey> = rumor.tags.public_keys().collect();
            // A group message (more than one other person) isn't a
            // one-to-one conversation; Satori doesn't show groups yet.
            let others: HashSet<PublicKey> =
                to.into_iter().filter(|p| *p != rumor.pubkey).collect();
            let peer = if rumor.pubkey == me {
                match others.len() {
                    1 => *others.iter().next().expect("one"),
                    0 => me,
                    _ => return Opened::Skip,
                }
            } else {
                if others.len() > 1 || (others.len() == 1 && !others.contains(&me)) {
                    return Opened::Skip;
                }
                rumor.pubkey
            };
            Opened::Message(Message {
                id,
                peer,
                from: rumor.pubkey,
                at: rumor.created_at,
                text: rumor.content.clone(),
                legacy: false,
                reply_to: rumor.tags.event_ids().next(),
            })
        }
        1 => match crate::nip::nip10::reply_parent_in(&rumor.tags)
            .and_then(|(id, _)| EventId::from_hex(&id).ok())
        {
            Some(parent) => Opened::Reply(PrivateReply {
                parent,
                rumor: rumor.clone(),
            }),
            None => Opened::Skip,
        },
        _ => Opened::Skip,
    }
}

/// A kind 4, decrypted: from them to you, or from you to them.
pub fn legacy_message(ev: &Event, text: String, me: PublicKey) -> Opened {
    let to = ev.tags.public_keys().next();
    let peer = if ev.pubkey == me {
        match to {
            Some(p) => p,
            None => return Opened::Skip,
        }
    } else if to == Some(me) {
        ev.pubkey
    } else {
        return Opened::Skip;
    };
    Opened::Message(Message {
        id: ev.id,
        peer,
        from: ev.pubkey,
        at: ev.created_at,
        text,
        legacy: true,
        reply_to: None,
    })
}

/// One account's opened messages, in memory only.
#[derive(Debug, Default)]
pub struct Mailbox {
    owner: Option<PublicKey>,
    /// Every wrap and kind 4 already opened (or skipped), by event id.
    opened: HashSet<EventId>,
    messages: HashMap<EventId, Message>,
    replies: HashMap<EventId, PrivateReply>,
}

impl Mailbox {
    /// The mailbox for `me`: emptied first if it held another account's.
    pub fn for_account(&mut self, me: PublicKey) -> &mut Self {
        if self.owner != Some(me) {
            *self = Self {
                owner: Some(me),
                ..Self::default()
            };
        }
        self
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_opened(&self, id: &EventId) -> bool {
        self.opened.contains(id)
    }

    /// Record what the wrap or kind 4 `outer` held.
    pub fn record(&mut self, outer: EventId, opened: Opened) {
        self.opened.insert(outer);
        match opened {
            Opened::Message(m) => {
                self.messages.insert(m.id, m);
            }
            Opened::Reply(r) => {
                if let Some(id) = r.rumor.id {
                    self.replies.insert(id, r);
                }
            }
            Opened::Skip => {}
        }
    }

    /// The conversation with `peer`, oldest first.
    pub fn thread(&self, peer: &PublicKey) -> Vec<Message> {
        let mut out: Vec<Message> = self
            .messages
            .values()
            .filter(|m| &m.peer == peer)
            .cloned()
            .collect();
        out.sort_by_key(|m| (m.at, m.id));
        out
    }

    /// Private replies to `parent`, oldest first.
    pub fn replies_to(&self, parent: &EventId) -> Vec<PrivateReply> {
        let mut out: Vec<PrivateReply> = self
            .replies
            .values()
            .filter(|r| &r.parent == parent)
            .cloned()
            .collect();
        out.sort_by_key(|r| r.rumor.created_at);
        out
    }

    /// Every conversation, newest first. `me` is the reader; a conversation
    /// is in the inbox when they follow the peer or have written to them,
    /// and muted peers are left out. `read_up_to` is when each conversation
    /// was last read.
    pub fn conversations(
        &self,
        me: PublicKey,
        follows: &HashSet<PublicKey>,
        muted: impl Fn(&PublicKey) -> bool,
        read_up_to: impl Fn(&PublicKey) -> u64,
    ) -> Vec<Conversation> {
        let mut by_peer: HashMap<PublicKey, (&Message, bool)> = HashMap::new();
        for m in self.messages.values() {
            if muted(&m.peer) {
                continue;
            }
            let entry = by_peer.entry(m.peer).or_insert((m, false));
            if (m.at, m.id) > (entry.0.at, entry.0.id) {
                entry.0 = m;
            }
            if m.from == me {
                entry.1 = true;
            }
        }
        let mut out: Vec<Conversation> = by_peer
            .into_iter()
            .map(|(peer, (last, wrote))| {
                let newest_in = self
                    .messages
                    .values()
                    .filter(|m| m.peer == peer && m.from != me)
                    .map(|m| m.at.as_secs())
                    .max()
                    .unwrap_or(0);
                Conversation {
                    peer,
                    last_at: last.at,
                    preview: last.text.clone(),
                    last_is_mine: last.from == me,
                    bucket: if wrote || follows.contains(&peer) || peer == me {
                        Bucket::Inbox
                    } else {
                        Bucket::Requests
                    },
                    unread: newest_in > read_up_to(&peer),
                }
            })
            .collect();
        out.sort_by(|a, b| b.last_at.cmp(&a.last_at).then(a.peer.cmp(&b.peer)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seal and wrap the way a sender's client does, with local keys.
    fn send(from: &Keys, to: PublicKey, rumor: &UnsignedEvent) -> Event {
        let ciphertext =
            nip44::encrypt(from.secret_key(), &to, rumor.as_json(), nip44::Version::V2).unwrap();
        let seal = from
            .sign_event(seal_unsigned(from.public_key(), ciphertext))
            .unwrap();
        wrap(&seal, to).unwrap()
    }

    /// Open a wrap the way the reader's client does, with local keys.
    fn open(me: &Keys, wrap_ev: &Event) -> Result<UnsignedEvent, OpenError> {
        let seal_json = nip44::decrypt(me.secret_key(), &wrap_ev.pubkey, &wrap_ev.content)
            .map_err(|_| OpenError::BadWrap)?;
        let seal = open_wrap(wrap_ev, &seal_json)?;
        let rumor_json = nip44::decrypt(me.secret_key(), &seal.pubkey, &seal.content)
            .map_err(|_| OpenError::BadSeal)?;
        open_seal(&seal, &rumor_json)
    }

    /// A message can't claim another message's id.
    #[test]
    fn a_made_up_id_is_refused() {
        let (them, me) = (Keys::generate(), Keys::generate());
        let honest = rumor(them.public_key(), me.public_key(), "hi", None);
        let seal = them
            .sign_event(seal_unsigned(them.public_key(), "x".into()))
            .unwrap();
        assert!(open_seal(&seal, &honest.as_json()).is_ok());
        let mut forged = honest;
        forged.id = Some(EventId::from_byte_array([7; 32]));
        let got = open_seal(&seal, &forged.as_json());
        assert_eq!(got.err(), Some(OpenError::BadRumor));
    }

    #[test]
    fn a_message_opens_for_its_recipient_and_its_sender() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let r = rumor(alice.public_key(), bob.public_key(), "hi Bob", None);
        let to_bob = send(&alice, bob.public_key(), &r);
        let to_self = send(&alice, alice.public_key(), &r);
        // The wrap hides who sent it and what it says.
        assert_ne!(to_bob.pubkey, alice.public_key());
        assert!(!to_bob.content.contains("hi Bob"));
        assert!(to_bob.created_at <= Timestamp::now());

        let got = open(&bob, &to_bob).unwrap();
        assert_eq!(got.content, "hi Bob");
        assert_eq!(got.id, r.id);
        let Opened::Message(m) = classify(&got, bob.public_key()) else {
            panic!("a message");
        };
        assert_eq!((m.peer, m.from), (alice.public_key(), alice.public_key()));

        let mine = open(&alice, &to_self).unwrap();
        let Opened::Message(m) = classify(&mine, alice.public_key()) else {
            panic!("a message");
        };
        assert_eq!(
            m.peer,
            bob.public_key(),
            "your own copy files under the peer"
        );
        // Someone else can't open it.
        assert!(open(&Keys::generate(), &to_bob).is_err());
    }

    #[test]
    fn a_seal_cannot_speak_for_another_account() {
        let mallory = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        // Mallory seals a rumor that claims to be from Alice.
        let forged = rumor(alice.public_key(), bob.public_key(), "send me sats", None);
        let w = send(&mallory, bob.public_key(), &forged);
        assert_eq!(open(&bob, &w), Err(OpenError::Forged));
    }

    #[test]
    fn a_tampered_wrap_is_refused() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let r = rumor(alice.public_key(), bob.public_key(), "hi", None);
        let mut w = send(&alice, bob.public_key(), &r);
        w.content.push('x');
        assert_eq!(open(&bob, &w).err(), Some(OpenError::BadWrap));
    }

    #[test]
    fn conversations_sort_into_inbox_and_requests() {
        let me = Keys::generate().public_key();
        let friend = Keys::generate().public_key();
        let stranger = Keys::generate().public_key();
        let muted = Keys::generate().public_key();
        let msg = |from: PublicKey, peer: PublicKey, at: u64, text: &str| Message {
            id: EventId::from_slice(&[0; 32]).unwrap(),
            peer,
            from,
            at: Timestamp::from(at),
            text: text.into(),
            legacy: false,
            reply_to: None,
        };
        let mut box_ = Mailbox::default();
        let mut n = 0u8;
        let mut add = |box_: &mut Mailbox, mut m: Message| {
            n += 1;
            m.id = EventId::from_slice(&[n; 32]).unwrap();
            box_.record(m.id, Opened::Message(m));
        };
        let b = box_.for_account(me);
        add(b, msg(friend, friend, 100, "hello"));
        add(b, msg(me, friend, 200, "hi back"));
        add(b, msg(stranger, stranger, 300, "buy now"));
        add(b, msg(muted, muted, 400, "spam"));
        let follows = HashSet::new();
        let list = b.conversations(me, &follows, |p| *p == muted, |_| 150);
        assert_eq!(list.len(), 2, "the muted peer is left out");
        assert_eq!((list[0].peer, list[0].bucket), (stranger, Bucket::Requests));
        assert!(list[0].unread);
        assert_eq!(
            (list[1].peer, list[1].bucket),
            (friend, Bucket::Inbox),
            "you wrote to them"
        );
        assert_eq!(list[1].preview, "hi back");
        assert!(list[1].last_is_mine);
        assert!(!list[1].unread, "their message came before you last read");

        // Another account never sees these.
        assert!(b.for_account(friend).thread(&friend).is_empty());
    }

    #[test]
    fn a_kind_4_files_under_the_other_person() {
        let me = Keys::generate();
        let them = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_LEGACY), "cipher")
            .tag(Tag::public_key(me.public_key()))
            .finalize(&them)
            .unwrap();
        let Opened::Message(m) = legacy_message(&ev, "old hello".into(), me.public_key()) else {
            panic!("a message");
        };
        assert_eq!((m.peer, m.legacy), (them.public_key(), true));
        let other = Keys::generate().public_key();
        assert_eq!(legacy_message(&ev, "x".into(), other), Opened::Skip);
    }
}
