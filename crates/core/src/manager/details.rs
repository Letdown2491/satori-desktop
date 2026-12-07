//! Who engaged with one post (D147): the reactions, zaps and reposts a
//! post's chevron opens, as Android's expanded post shows them.
//!
//! Fetched only when asked, so feeds don't pay for it: the post's id as an
//! `#e` filter on the read set and on the author's inbox relays, the same
//! routing a thread uses for replies.

use super::*;
use std::collections::BTreeSet;

/// One person's reaction. `content` is `+` for a plain like.
#[derive(Clone, Debug, PartialEq)]
pub struct Reaction {
    pub who: PublicKey,
    pub content: String,
    /// A NIP-30 custom emoji's picture, when the reaction is `:code:`.
    pub emoji_url: Option<String>,
}

/// One zap. `who` is None for an anonymous zap, or a receipt whose
/// request doesn't check out.
#[derive(Clone, Debug, PartialEq)]
pub struct Zap {
    pub who: Option<PublicKey>,
    pub sats: u64,
    pub message: String,
}

/// A post's engagement, newest first within each kind (zaps by amount).
#[derive(Clone, Debug, Default)]
pub struct EngagementDetails {
    pub reactions: Vec<Reaction>,
    pub zaps: Vec<Zap>,
    pub reposts: Vec<PublicKey>,
    pub profiles: Vec<Profile>,
}

impl EngagementDetails {
    pub fn is_empty(&self) -> bool {
        self.reactions.is_empty() && self.zaps.is_empty() && self.reposts.is_empty()
    }
}

/// The engagement kinds asked for.
const KINDS: [u16; 4] = [7, 9735, 6, 16];
/// The author inbox relays asked (the thread's choice).
const INBOX_RELAYS: usize = 6;
/// The most events asked per query: a viral post's long tail adds
/// little to a list someone reads.
const LIMIT: usize = 500;

/// The last `e` tag's id (NIP-25: a reaction's target is its last `e`).
fn last_e(ev: &Event) -> Option<EventId> {
    ev.tags.event_ids().last()
}

/// Sort fetched events into a post's engagement. Pure, so it is tested
/// without relays: events about other posts, muted people's and deleted
/// ones are dropped, each person counts once per kind, and dislikes
/// (`-`) are left out, as Android does.
pub fn sort_engagement(
    post: EventId,
    events: impl IntoIterator<Item = Event>,
) -> EngagementDetails {
    let mut events: Vec<Event> = events.into_iter().collect();
    events.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    events.dedup_by_key(|e| e.id);
    let mut out = EngagementDetails::default();
    let mut reacted: HashSet<PublicKey> = HashSet::new();
    let mut reposted: HashSet<PublicKey> = HashSet::new();
    for ev in events {
        if crate::deletions::is_deleted(&ev) {
            continue;
        }
        match u16::from(ev.kind) {
            7 => {
                if last_e(&ev) != Some(post)
                    || crate::filter::is_muted(&ev.pubkey)
                    || !reacted.insert(ev.pubkey)
                {
                    continue;
                }
                let content = match ev.content.trim() {
                    "" | "+" => "+".to_string(),
                    "-" => continue,
                    other => other.to_string(),
                };
                let emoji_url = content
                    .strip_prefix(':')
                    .and_then(|c| c.strip_suffix(':'))
                    .and_then(|code| {
                        crate::nip::fields::emoji_tags(&ev)
                            .into_iter()
                            .find(|(c, _)| c == code)
                            .map(|(_, url)| url)
                    });
                out.reactions.push(Reaction {
                    who: ev.pubkey,
                    content,
                    emoji_url,
                });
            }
            6 | 16 => {
                if !ev.tags.event_ids().any(|id| id == post)
                    || crate::filter::is_muted(&ev.pubkey)
                    || !reposted.insert(ev.pubkey)
                {
                    continue;
                }
                out.reposts.push(ev.pubkey);
            }
            9735 => {
                if last_e(&ev) != Some(post) {
                    continue;
                }
                let info = crate::notifications::parse_zap_receipt(&ev);
                if info.sats == 0 || info.sender.is_some_and(|pk| crate::filter::is_muted(&pk)) {
                    continue;
                }
                out.zaps.push(Zap {
                    who: info.sender,
                    sats: info.sats,
                    message: info.message,
                });
            }
            _ => {}
        }
    }
    // Biggest zaps first; the sort is stable, so equal amounts stay
    // newest first.
    out.zaps.sort_by_key(|z| std::cmp::Reverse(z.sats));
    out
}

impl Core {
    /// Who reacted to, zapped and reposted `post` (D147). One answer, sent
    /// when the relays have replied; an empty answer means nobody has, or
    /// the relays couldn't be reached.
    pub fn engagement_details(
        self: &Arc<Self>,
        post: &Event,
    ) -> mpsc::UnboundedReceiver<EngagementDetails> {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        let id = post.id;
        let author = post.pubkey;
        self.rt.spawn(async move {
            let Ok(active) = this.active().await else {
                let _ = tx.send(EngagementDetails::default());
                return;
            };
            let filter = Filter::new()
                .kinds(KINDS.map(Kind::Custom))
                .event(id)
                .limit(LIMIT);
            let inbox = async {
                let lists = active.pool.relay_lists(&[author]).await;
                let mut urls = lists
                    .get(&author.to_string())
                    .map(|l| l.read.clone())
                    .unwrap_or_default();
                urls.truncate(INBOX_RELAYS);
                if urls.is_empty() {
                    return BTreeSet::new();
                }
                active.pool.get_from(&urls, &filter).await
            };
            let (read_set, from_inbox) =
                futures_util::future::join(active.pool.get(filter.clone()), inbox).await;
            let mut details = sort_engagement(
                id,
                read_set.unwrap_or_default().into_iter().chain(from_inbox),
            );
            let mut people: Vec<PublicKey> = Vec::new();
            let mut seen: HashSet<PublicKey> = HashSet::new();
            let everyone = details
                .reactions
                .iter()
                .map(|r| r.who)
                .chain(details.zaps.iter().filter_map(|z| z.who))
                .chain(details.reposts.iter().copied());
            for pk in everyone {
                if seen.insert(pk) {
                    people.push(pk);
                }
            }
            details.profiles = Self::profiles_of(&active, people).await;
            let _ = tx.send(details);
        });
        rx
    }

    /// The stored profiles of `people`; the missing ones warm in the
    /// background, like a feed page's authors.
    async fn profiles_of(active: &Active, people: Vec<PublicKey>) -> Vec<Profile> {
        let stored = active
            .pool
            .store
            .profiles(&people)
            .await
            .unwrap_or_default();
        let profiles: Vec<Profile> = stored.iter().filter_map(Profile::from_event).collect();
        let have: HashSet<PublicKey> = profiles.iter().map(|p| p.pubkey).collect();
        active
            .profiles
            .warm(people.into_iter().filter(|pk| !have.contains(pk)).collect());
        profiles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post_by(keys: &Keys) -> Event {
        EventBuilder::new(Kind::TextNote, "hello")
            .finalize(keys)
            .expect("signs")
    }

    fn reaction(keys: &Keys, to: &Event, content: &str, at: u64) -> Event {
        EventBuilder::new(Kind::Reaction, content)
            .tags([Tag::event(to.id), Tag::public_key(to.pubkey)])
            .custom_created_at(Timestamp::from(at))
            .finalize(keys)
            .expect("signs")
    }

    #[test]
    fn one_reaction_per_person_and_no_dislikes() {
        let author = Keys::generate();
        let post = post_by(&author);
        let alice = Keys::generate();
        let bob = Keys::generate();
        let carol = Keys::generate();
        let other = EventBuilder::new(Kind::TextNote, "another post")
            .finalize(&author)
            .expect("signs");
        let details = sort_engagement(
            post.id,
            [
                reaction(&alice, &post, "+", 10),
                reaction(&alice, &post, "🔥", 20),
                reaction(&bob, &post, "-", 30),
                reaction(&carol, &other, "+", 40),
            ],
        );
        // Alice's newest reaction wins; Bob's dislike and Carol's
        // reaction to another post are left out.
        assert_eq!(details.reactions.len(), 1);
        assert_eq!(details.reactions[0].who, alice.public_key());
        assert_eq!(details.reactions[0].content, "🔥");
    }

    #[test]
    fn reposts_count_each_person_once() {
        let author = Keys::generate();
        let post = post_by(&author);
        let dave = Keys::generate();
        let repost = |at: u64| {
            EventBuilder::new(Kind::Repost, "")
                .tags([Tag::event(post.id), Tag::public_key(post.pubkey)])
                .custom_created_at(Timestamp::from(at))
                .finalize(&dave)
                .expect("signs")
        };
        let details = sort_engagement(post.id, [repost(1), repost(2)]);
        assert_eq!(details.reposts, vec![dave.public_key()]);
        assert!(details.zaps.is_empty());
    }
}
