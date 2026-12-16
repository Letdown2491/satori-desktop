//! Conversations (#102, D168): every reply and comment under a post, for
//! notes (NIP-10) and for everything that takes NIP-22 comments.
//!
//! Two searches cover each other's gaps. By root: comments name the post
//! the conversation is about in their uppercase tags, however deep they
//! are. By parent: apps that leave those out, and notes, are found by
//! walking down from what's already known. What comes back is checked
//! against the post before it's shown.

use super::*;
use crate::nip::comment::{self, CommentTarget, Ref};

const COMMENT: Kind = Kind::Custom(1111);
/// Events one search asks each relay for. A full answer means there may
/// be more.
const PAGE_LIMIT: usize = 200;
/// How deep the walk goes past what the first search found.
const MAX_ROUNDS: usize = 10;
/// Pages read for one step of the walk, when an answer comes back full.
const WALK_PAGES: usize = 5;
/// Replies one load stops looking for more at. Older ones load when
/// asked for.
const MAX_REPLIES: usize = 2000;
/// The post author's inbox relays asked (their read list's first few; a
/// long list is mostly redundancy).
const INBOX_RELAYS: usize = 6;

/// The post a conversation hangs on, and how to look for its replies.
#[derive(Debug, Clone, Default)]
struct Scope {
    id: Option<EventId>,
    /// `kind:author:d`, for a post that can be edited.
    address: Option<String>,
    author: Option<PublicKey>,
}

impl Scope {
    fn of(ev: &Event) -> Self {
        // A comment is nobody's address.
        let address = match ev.kind == COMMENT {
            true => None,
            false => CommentTarget::for_event(ev).address_string(),
        };
        Self {
            id: Some(ev.id),
            address,
            author: Some(ev.pubkey),
        }
    }

    fn of_target(target: &CommentTarget) -> Self {
        let (id, author) = match target {
            CommentTarget::Event { id, author, .. } => (Some(*id), author),
            CommentTarget::Address { author, .. } => (None, author),
        };
        Self {
            id,
            address: target.address_string(),
            author: Some(*author),
        }
    }

    fn filters(&self, until: Option<u64>) -> Vec<Filter> {
        let mut out = Vec::new();
        let mut add = |filter: Filter| {
            let filter = filter.limit(PAGE_LIMIT);
            out.push(match until {
                Some(at) => filter.until(Timestamp::from(at)),
                None => filter,
            });
        };
        let comments = || Filter::new().kind(COMMENT);
        if let Some(id) = self.id {
            add(Filter::new().kinds([Kind::TextNote, COMMENT]).event(id));
            add(comments().custom_tag(SingleLetterTag::UPPERCASE_E, id.to_hex()));
        }
        if let Some(address) = &self.address {
            add(comments().custom_tag(SingleLetterTag::UPPERCASE_A, address));
            add(comments().custom_tag(SingleLetterTag::LOWERCASE_A, address));
        }
        out
    }

    fn is(&self, r: &Ref) -> bool {
        match r {
            Ref::Event(id) => self.id == Some(*id),
            Ref::Address { .. } => self.address.as_ref() == Some(&r.value()),
            Ref::Url(_) => false,
        }
    }

    /// Whether `ev` names this post as what it answers, or as what its
    /// conversation is about.
    fn named_by(&self, ev: &Event) -> bool {
        if ev.kind == COMMENT {
            let refs = comment::parse_refs(ev);
            return [refs.parent, refs.root]
                .iter()
                .flatten()
                .any(|r| self.is(r));
        }
        // A quote or a mention isn't an answer.
        self.id
            .is_some_and(|id| crate::nip::nip10::answers(ev, &id.to_hex()))
    }

    /// The events that belong to this conversation: those that name the
    /// post, and those that answer one of them.
    fn members(&self, found: &HashMap<EventId, Event>) -> Vec<Event> {
        let mut under: HashMap<EventId, Vec<&Event>> = HashMap::new();
        let mut next: Vec<&Event> = Vec::new();
        for ev in found.values() {
            if self.id == Some(ev.id) {
                continue;
            }
            if self.named_by(ev) {
                next.push(ev);
            } else if let Some(Ref::Event(parent)) = comment::parent_ref(ev) {
                under.entry(parent).or_default().push(ev);
            }
        }
        let mut out: HashMap<EventId, Event> = HashMap::new();
        while let Some(ev) = next.pop() {
            if out.insert(ev.id, ev.clone()).is_none() {
                next.extend(under.get(&ev.id).into_iter().flatten());
            }
        }
        out.into_values().collect()
    }
}

/// Drop the deleted, the muted and (by the setting) machine notes, and
/// put the rest in order, oldest first.
pub fn tidy_replies(replies: &mut Vec<Event>) {
    let machines = crate::store::machine_notes_hidden();
    replies.retain(|e| {
        !deletions::is_deleted(e)
            && !crate::filter::is_muted(&e.pubkey)
            && !(machines && e.kind == Kind::TextNote && crate::store::is_machine_note(e))
    });
    let mut seen: HashSet<EventId> = HashSet::new();
    replies.retain(|e| seen.insert(e.id));
    replies.sort_by_key(|e| (e.created_at, e.id));
}

/// Where the next page starts when an answer came back full: everything
/// newer than its `PAGE_LIMIT`th event is here, whichever relay sent it.
fn next_page(got: &[Event], until: Option<u64>) -> Option<u64> {
    let mut times: Vec<u64> = got.iter().map(|e| e.created_at.as_secs()).collect();
    times.sort_unstable_by(|a, b| b.cmp(a));
    let at = *times.get(PAGE_LIMIT - 1)?;
    // A whole page in one second would otherwise ask for itself forever.
    Some(if until == Some(at) {
        at.saturating_sub(1)
    } else {
        at
    })
}

/// How a page of replies is reported: `Replies` or `Comments`.
type Wrap = fn(Vec<Event>, Vec<Profile>) -> FeedEvent;

/// One load in progress.
struct Load<'a> {
    active: &'a Active,
    scope: Scope,
    found: HashMap<EventId, Event>,
    /// What the pane shows, to stay quiet when nothing changed.
    sent: Option<Vec<EventId>>,
    tx: &'a mpsc::UnboundedSender<FeedEvent>,
    wrap: Wrap,
}

impl Load<'_> {
    fn absorb(&mut self, events: impl IntoIterator<Item = Event>) {
        self.found.extend(
            events
                .into_iter()
                .filter(|e| e.kind == Kind::TextNote || e.kind == COMMENT)
                .filter(|e| !nip40::is_expired(e))
                .map(|e| (e.id, e)),
        );
    }

    /// Send what there is, if it's new. False when nobody is listening.
    async fn send(&mut self) -> bool {
        let mut replies = self.scope.members(&self.found);
        tidy_replies(&mut replies);
        let ids: Vec<EventId> = replies.iter().map(|e| e.id).collect();
        if self.sent.as_ref() == Some(&ids) {
            return !self.tx.is_closed();
        }
        self.sent = Some(ids);
        let profiles = Core::stored_profiles(self.active, &replies).await;
        self.tx.send((self.wrap)(replies, profiles)).is_ok()
    }

    async fn stored(&self, filters: Vec<Filter>) -> Vec<Event> {
        let mut out = Vec::new();
        for filter in filters {
            let filter = filter.limit(MAX_REPLIES);
            out.extend(
                self.active
                    .pool
                    .store
                    .events(filter)
                    .await
                    .unwrap_or_default(),
            );
        }
        out
    }

    /// Filters for the answers to `ids`.
    fn answers_to(ids: &[EventId]) -> Vec<Filter> {
        outbox::chunk(ids, outbox::MAX_ETAGS_PER_FILTER)
            .into_iter()
            .map(|ids| {
                Filter::new()
                    .kinds([Kind::TextNote, COMMENT])
                    .events(ids)
                    .limit(PAGE_LIMIT)
            })
            .collect()
    }

    /// The conversation's events nobody has asked about yet. Muted and
    /// deleted ones count: the answers to them are still shown.
    fn frontier(&self, asked: &HashSet<EventId>) -> Vec<EventId> {
        self.scope
            .members(&self.found)
            .iter()
            .map(|e| e.id)
            .filter(|id| !asked.contains(id))
            .collect()
    }

    /// Everything in the store, walked to the bottom.
    async fn walk_store(&mut self, until: Option<u64>) {
        let first = self.stored(self.scope.filters(until)).await;
        self.absorb(first);
        let mut asked = HashSet::new();
        while self.found.len() < MAX_REPLIES {
            let ids = self.frontier(&asked);
            if ids.is_empty() {
                return;
            }
            let more = self.stored(Self::answers_to(&ids)).await;
            asked.extend(ids);
            self.absorb(more);
        }
    }

    /// Ask the relays by root and by parent. Returns where an older page
    /// would start, if an answer came back full.
    async fn ask_relays(&mut self, until: Option<u64>) -> Option<u64> {
        let active = self.active;
        let pool = &active.pool;
        let author = self.scope.author;
        let filters = self.scope.filters(until);
        let asks = futures_util::future::join_all(filters.iter().map(|f| pool.get(f.clone())));
        // The author's inbox: replies are sent there, so that is where
        // they're most complete.
        let inbox = async {
            let Some(author) = author else {
                return Vec::new();
            };
            let lists = pool.relay_lists(&[author]).await;
            let mut urls = lists
                .get(&author.to_string())
                .map(|l| l.read.clone())
                .unwrap_or_default();
            urls.truncate(INBOX_RELAYS);
            if urls.is_empty() {
                return Vec::new();
            }
            futures_util::future::join_all(filters.iter().map(|f| pool.get_from(&urls, f))).await
        };
        let (inbox, asks) = (std::pin::pin!(inbox), std::pin::pin!(asks));
        use futures_util::future::Either;
        // Our own relays usually answer first: show that while the
        // author's are still being looked up.
        let (asked, inbox) = match futures_util::future::select(asks, inbox).await {
            Either::Left((asked, inbox)) => {
                let events = asked.iter().flatten().flatten().cloned();
                self.absorb(events.collect::<Vec<_>>());
                if !self.found.is_empty() {
                    self.send().await;
                }
                (asked, inbox.await)
            }
            Either::Right((inbox, asks)) => (asks.await, inbox),
        };
        let mut answers: Vec<Vec<Event>> = asked
            .into_iter()
            .map(|got| got.unwrap_or_default().into_iter().collect())
            .collect();
        for (all, more) in answers.iter_mut().zip(inbox) {
            let have: HashSet<EventId> = all.iter().map(|e| e.id).collect();
            all.extend(more.into_iter().filter(|e| !have.contains(&e.id)));
        }
        let older = answers.iter().filter_map(|got| next_page(got, until)).max();
        self.absorb(answers.into_iter().flatten());
        older
    }

    /// Look for answers to everything found so far, and for deletions of
    /// it (by id: these people are rarely follows, so nothing else
    /// fetches theirs), until a round finds nothing new.
    async fn walk_relays(&mut self) {
        let mut asked = HashSet::new();
        for round in 0..MAX_ROUNDS {
            let ids = self.frontier(&asked);
            // Full: the first round still runs, for the deletions.
            let full = round > 0 && self.found.len() >= MAX_REPLIES;
            if ids.is_empty() || full {
                return;
            }
            asked.extend(ids.iter().copied());
            let pool = &self.active.pool;
            let answers = futures_util::future::join_all(Self::answers_to(&ids).into_iter().map(
                |filter| async move {
                    let mut all: Vec<Event> = Vec::new();
                    let mut until = None;
                    for _ in 0..WALK_PAGES {
                        let ask = match until {
                            Some(at) => filter.clone().until(Timestamp::from(at)),
                            None => filter.clone(),
                        };
                        let got: Vec<Event> = pool
                            .get(ask)
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                        let next = next_page(&got, until);
                        all.extend(got);
                        until = match next {
                            Some(at) => Some(at),
                            None => break,
                        };
                    }
                    all
                },
            ));
            // The pool records the deletions it fetches; tidying applies
            // them.
            let deletions = futures_util::future::join_all(
                outbox::chunk(&ids, outbox::MAX_ETAGS_PER_FILTER)
                    .into_iter()
                    .map(|ids| {
                        let limit = ids.len() * 2;
                        let kind = Kind::EventDeletion;
                        pool.get(Filter::new().kind(kind).events(ids).limit(limit))
                    }),
            );
            let (answers, _) = futures_util::future::join(answers, deletions).await;
            self.absorb(answers.into_iter().flatten());
            if !self.send().await {
                return; // the pane closed
            }
        }
    }
}

impl Core {
    /// The replies to a post, with their own replies: what's stored first,
    /// then what the relays add. Each landing is the whole set so far.
    pub fn thread(self: &Arc<Self>, id: EventId) -> FeedRx {
        let scope = Scope {
            id: Some(id),
            ..Scope::default()
        };
        self.converse(scope, None, Vec::new(), FeedEvent::Replies)
    }

    /// [`Core::thread`] for a post at hand. It also finds comments on
    /// other versions of a post that can be edited, from the start.
    pub fn conversation(self: &Arc<Self>, ev: &Event) -> FeedRx {
        self.converse(Scope::of(ev), None, Vec::new(), FeedEvent::Replies)
    }

    /// Older replies than a load reached (`FeedEvent::MoreReplies`),
    /// added to the ones already `shown`.
    pub fn conversation_older(
        self: &Arc<Self>,
        ev: &Event,
        until: u64,
        shown: Vec<Event>,
    ) -> FeedRx {
        self.converse(Scope::of(ev), Some(until), shown, FeedEvent::Replies)
    }

    /// Comments on a target, with the answers to them, oldest first.
    pub fn comments(self: &Arc<Self>, target: CommentTarget) -> FeedRx {
        let scope = Scope::of_target(&target);
        self.converse(scope, None, Vec::new(), FeedEvent::Comments)
    }

    fn converse(
        self: &Arc<Self>,
        scope: Scope,
        until: Option<u64>,
        shown: Vec<Event>,
        wrap: Wrap,
    ) -> FeedRx {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let active = match this.active().await {
                Ok(a) => a,
                Err(e) => {
                    let _ = tx.send(FeedEvent::Failed(e.to_string()));
                    return;
                }
            };
            let mut load = Load {
                active: &active,
                scope,
                found: HashMap::new(),
                sent: None,
                tx: &tx,
                wrap,
            };
            load.learn_post().await;
            load.absorb(shown);
            load.walk_store(until).await;
            if !load.found.is_empty() && !load.send().await {
                return;
            }
            let mut older = load.ask_relays(until).await;
            // The post itself may have landed meanwhile (a cold open by
            // id), and with it its address or its conversation.
            if load.learn_post().await {
                older = older.max(load.ask_relays(until).await);
            }
            // An empty thread is news too: the pane stops saying it's
            // loading.
            if !load.send().await || tx.send(FeedEvent::MoreReplies(older)).is_err() {
                return;
            }
            load.walk_relays().await;
        });
        rx
    }

    /// The stored profiles of these events' authors.
    async fn stored_profiles(active: &Active, events: &[Event]) -> Vec<Profile> {
        let authors: Vec<PublicKey> = events.iter().map(|e| e.pubkey).collect();
        let cached = active
            .pool
            .store
            .profiles(&authors)
            .await
            .unwrap_or_default();
        cached.iter().filter_map(Profile::from_event).collect()
    }

    /// Walk up from a post to the root: each hop follows its parent
    /// through `resolve_event` (store first, then the parent author's
    /// relays and hints, then the indexers), or by address when the
    /// parent can be edited. So a reply whose app wrote no root tag still
    /// reaches the true root. Sends the chain (root first) after every
    /// hop. Stops at the root, a parent no relay has (the gap flag), a
    /// cycle, or after MAX_ANCESTORS hops.
    pub fn ancestors(self: &Arc<Self>, focus: Event) -> FeedRx {
        const MAX_ANCESTORS: usize = 24;
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Arc::clone(self);
        self.rt.spawn(async move {
            let Ok(active) = this.active().await else {
                return;
            };
            let mut chain: Vec<Event> = Vec::new();
            let mut seen: HashSet<EventId> = HashSet::from([focus.id]);
            let mut cur = focus;
            for _ in 0..MAX_ANCESTORS {
                let parent = match comment::parent_ref(&cur) {
                    Some(Ref::Event(id)) => {
                        let (hints, author) = parent_hints(&cur, &id);
                        this.resolve_event(&active, id, hints, author).await
                    }
                    Some(Ref::Address { kind, author, d }) => {
                        this.resolve_address(&active, kind, author, &d, Vec::new())
                            .await
                    }
                    // A page on the web, or the root.
                    Some(Ref::Url(_)) | None => return,
                };
                let gap = parent.is_none();
                if let Some(parent) = parent {
                    if !seen.insert(parent.id) {
                        return;
                    }
                    chain.insert(0, parent.clone());
                    cur = parent;
                }
                let profiles = Self::stored_profiles(&active, &chain).await;
                let page = FeedEvent::Ancestors(chain.clone(), profiles, gap);
                if tx.send(page).is_err() || gap {
                    return;
                }
            }
        });
        rx
    }
}

impl Load<'_> {
    /// Fill in what only the post itself says, if the store has it.
    /// True when that adds something to ask for.
    async fn learn_post(&mut self) -> bool {
        let Some(id) = self.scope.id.filter(|_| self.scope.author.is_none()) else {
            return false;
        };
        let Ok(Some(ev)) = self.active.pool.store.event_by_id(id).await else {
            return false;
        };
        self.scope = Scope::of(&ev);
        true
    }
}

/// Where to look for a parent: the relays its tag names, and its author,
/// when the reply says who that is (NIP-10's optional fifth element, or a
/// comment's lowercase `p`, which is the parent's author by spec).
fn parent_hints(ev: &Event, parent: &EventId) -> (Vec<String>, Option<PublicKey>) {
    let hex = parent.to_hex();
    let tag = ev.tags.iter().find_map(|t| {
        let parts = t.as_slice();
        (parts.first().map(String::as_str) == Some("e") && parts.get(1) == Some(&hex))
            .then_some(parts)
    });
    let relays = tag
        .and_then(|t| t.get(2))
        .filter(|url| !url.is_empty())
        .cloned()
        .into_iter()
        .collect();
    let named = tag
        .and_then(|t| t.get(4))
        .and_then(|pk| PublicKey::from_hex(pk).ok());
    let author = named.or_else(|| {
        (ev.kind == COMMENT)
            .then(|| comment::parse_refs(ev).parent_author)
            .flatten()
    });
    (relays, author)
}

#[cfg(test)]
mod tests {
    use super::super::drafts::tests::{finish, signed_in};
    use super::*;
    use crate::test_relay::pool_with_mock;

    fn event(keys: &Keys, kind: u16, at: u64, tags: &[(&str, &str)], text: &str) -> Event {
        let tags = tags
            .iter()
            .map(|(name, value)| Tag::custom(*name, [*value]));
        EventBuilder::new(Kind::from_u16(kind), text)
            .tags(tags)
            .custom_created_at(Timestamp::from(at))
            .finalize(keys)
            .unwrap()
    }

    /// Signed in, with the relay as the account's own in its list, so no
    /// load waits for a list nobody has.
    async fn signed_in_at(pool: Pool, url: &str, keys: &Keys) -> (Arc<Core>, Active) {
        let list = event(keys, 10002, 1, &[("r", url)], "");
        let _ = pool.store.save(&list).await;
        signed_in(pool, url, keys)
    }

    /// The last full set a load sent, and where older ones start.
    async fn loaded(mut rx: FeedRx) -> (Vec<String>, Option<u64>) {
        let (mut texts, mut older) = (Vec::new(), None);
        while let Some(ev) = rx.recv().await {
            match ev {
                FeedEvent::Replies(events, _) | FeedEvent::Comments(events, _) => {
                    texts = events.into_iter().map(|e| e.content).collect();
                }
                FeedEvent::MoreReplies(at) => older = at,
                _ => {}
            }
        }
        (texts, older)
    }

    #[test]
    fn parents_come_with_relays_and_authors() {
        let keys = Keys::generate();
        let parent = event(&keys, 1, 1, &[], "p").id;
        let author = Keys::generate().public_key();
        let hex = parent.to_hex();
        let e = |values: &[&str]| Tag::custom("e", values.iter().copied());
        let sign = |kind: Kind, tags: Vec<Tag>| {
            let ev = EventBuilder::new(kind, "x").tags(tags);
            ev.finalize(&keys).unwrap()
        };
        let who = author.to_hex();
        let note = sign(Kind::TextNote, vec![e(&[&hex, "wss://r", "reply", &who])]);
        let expect = (vec!["wss://r".to_string()], Some(author));
        assert_eq!(parent_hints(&note, &parent), expect);
        // A comment's lowercase p is the parent's author.
        let p = Tag::public_key(author);
        let comment = sign(COMMENT, vec![e(&[&hex]), p.clone()]);
        assert_eq!(parent_hints(&comment, &parent), (vec![], Some(author)));
        // A note's p tag only mentions someone.
        let note = sign(Kind::TextNote, vec![e(&[&hex]), p]);
        assert_eq!(parent_hints(&note, &parent), (vec![], None));
    }

    /// Ten levels deep, for an article and a picture without an address,
    /// with the tags apps really send: all of them, or only the parent's.
    /// Comments on the article's other version, and strangers' comments,
    /// sort themselves out.
    #[tokio::test(flavor = "multi_thread")]
    async fn whole_conversations_load() {
        let (_guard, mock, pool, url) = pool_with_mock("conversation").await;
        let keys = Keys::generate();
        let (core, active) = signed_in_at(pool, &url, &keys).await;
        let article = event(&keys, 30023, 10, &[("d", "post")], "article");
        let picture = event(&keys, 20, 10, &[], "picture");
        let address = CommentTarget::for_event(&article).address_string().unwrap();
        for (post, full) in [
            (&article, true),
            (&article, false),
            (&picture, true),
            (&picture, false),
        ] {
            let id = post.id.to_hex();
            let (letter, value) = match post.kind.as_u16() {
                30023 => ("a", address.as_str()),
                _ => ("e", id.as_str()),
            };
            let upper = letter.to_uppercase();
            let mut expect: Vec<String> = Vec::new();
            let mut parent: Option<Event> = None;
            for depth in 0..10u64 {
                let text = format!("{letter} {full} {depth}");
                let up = parent.as_ref().map(|p| p.id.to_hex());
                let mut tags = match &up {
                    Some(up) => vec![("e", up.as_str()), ("k", "1111")],
                    None => vec![(letter, value)],
                };
                if full {
                    tags.push((upper.as_str(), value));
                }
                let ev = event(&Keys::generate(), 1111, 100 + depth, &tags, &text);
                mock.seed([ev.clone()]);
                parent = Some(ev);
                expect.push(text);
            }
            let (got, older) = loaded(core.conversation(post)).await;
            let mine: Vec<&String> = got
                .iter()
                .filter(|t| t.starts_with(&format!("{letter} {full}")))
                .collect();
            assert_eq!(mine, expect.iter().collect::<Vec<_>>());
            assert_eq!(older, None);
        }
        // Only the address: what satori-web asks for.
        let (got, _) = loaded(core.comments(CommentTarget::for_event(&article))).await;
        assert_eq!(got.len(), 20);

        // Another version of the article has the same comments.
        let edited = event(&keys, 30023, 20, &[("d", "post")], "edited");
        let (got, _) = loaded(core.conversation(&edited)).await;
        assert_eq!(got.len(), 20);

        // An opened comment shows what's under it, not its siblings.
        let all = mock.stored(COMMENT);
        let third = all.iter().find(|e| e.content == "a true 3").unwrap();
        let (got, _) = loaded(core.conversation(third)).await;
        let under: Vec<String> = (4..10).map(|n| format!("a true {n}")).collect();
        assert_eq!(got, under);
        // By id alone it works the same once the post is known.
        let _ = active.pool.store.save(third).await;
        assert_eq!(loaded(core.thread(third.id)).await.0, under);
        finish(core, active).await;
    }

    /// Notes: deep replies that name only their parent are found, quotes
    /// and mentions aren't replies, deletions work at any depth, and the
    /// answers to a deleted reply stay.
    #[tokio::test(flavor = "multi_thread")]
    async fn note_threads_go_deep_and_drop_the_deleted() {
        let (_guard, mock, pool, url) = pool_with_mock("conversation-notes").await;
        let me = Keys::generate();
        let (core, active) = signed_in_at(pool, &url, &me).await;
        let root = event(&me, 1, 1, &[], "root");
        let id = root.id.to_hex();
        mock.seed([event(&me, 1, 2, &[("e", &id), ("q", &id)], "quote")]);
        let (mut parent, mut deleted) = (root.clone(), None);
        for depth in 0..6u64 {
            let who = Keys::generate();
            let up = parent.id.to_hex();
            let ev = event(&who, 1, 10 + depth, &[("e", &up)], &format!("{depth}"));
            mock.seed([ev.clone()]);
            if depth == 3 {
                deleted = Some((who, ev.id.to_hex()));
            }
            parent = ev;
        }
        let (got, _) = loaded(core.conversation(&root)).await;
        assert_eq!(got, ["0", "1", "2", "3", "4", "5"]);
        let (who, gone) = deleted.unwrap();
        mock.seed([event(&who, 5, 99, &[("e", &gone)], "")]);
        let (got, _) = loaded(core.conversation(&root)).await;
        assert_eq!(got, ["0", "1", "2", "4", "5"]);
        finish(core, active).await;
    }

    /// More replies than one answer holds: the rest load page by page,
    /// and the pane is told when there are no more.
    #[tokio::test(flavor = "multi_thread")]
    async fn long_conversations_load_in_pages() {
        let (_guard, mock, pool, url) = pool_with_mock("conversation-pages").await;
        let me = Keys::generate();
        let (core, active) = signed_in_at(pool, &url, &me).await;
        let post = event(&me, 20, 1, &[], "picture");
        let id = post.id.to_hex();
        let tags = [("E", id.as_str()), ("e", id.as_str())];
        mock.seed((0..450).map(|n| event(&me, 1111, 1000 + n, &tags, &format!("{n}"))));
        let mut rx = core.conversation(&post);
        let (mut shown, mut pages) = (Vec::new(), 0);
        loop {
            let mut older = None;
            while let Some(ev) = rx.recv().await {
                match ev {
                    FeedEvent::Replies(events, _) => shown = events,
                    FeedEvent::MoreReplies(at) => older = at,
                    _ => {}
                }
            }
            pages += 1;
            let Some(at) = older else { break };
            assert!(shown.len() < 450 && pages < 5);
            rx = core.conversation_older(&post, at, shown.clone());
        }
        assert_eq!((shown.len(), pages), (450, 3));
        finish(core, active).await;
    }

    /// The way up from a comment reaches a post by its address.
    #[tokio::test(flavor = "multi_thread")]
    async fn ancestors_follow_an_address() {
        let (_guard, mock, pool, url) = pool_with_mock("conversation-up").await;
        let me = Keys::generate();
        let (core, active) = signed_in_at(pool, &url, &me).await;
        let article = event(&me, 30023, 10, &[("d", "post")], "article");
        let top = EventBuilder::new(COMMENT, "top")
            .tags(comment::reply_tags(
                &article,
                &CommentTarget::for_event(&article),
            ))
            .finalize(&me)
            .unwrap();
        let under = EventBuilder::new(COMMENT, "under")
            .tags(comment::reply_tags(&top, &CommentTarget::for_event(&top)))
            .finalize(&me)
            .unwrap();
        mock.seed([article]);
        // A parent is looked up at its author's relays and the indexers;
        // neither is the mock, so this one comes from the store.
        let _ = active.pool.store.save(&top).await;
        let mut rx = core.ancestors(under);
        let mut chain = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let FeedEvent::Ancestors(events, _, gap) = ev {
                assert!(!gap);
                chain = events.into_iter().map(|e| e.content).collect();
            }
        }
        assert_eq!(chain, ["article", "top"]);
        finish(core, active).await;
    }
}
