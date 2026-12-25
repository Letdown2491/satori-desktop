# Satori parity matrix

A checklist of every surface the three apps are supposed to share, with what each
one actually has. `docs/design.md` says what "shared" means; this says whether it
is true yet, and points at the evidence.

**Status: draft, Dec 16 2026.** The Web column is now filled from the satori-web
source. The Desktop and Android columns are still mostly changelog claims, not
verified code; the review should spot-check them the way the Web column was
checked. Cells marked `?` are unknown and need a look at the code.

## How to read a cell

- A version like `0.20` or `1.8.0` means the changelog claims it shipped there.
  That is a claim, not a verified fact.
- `n/a` means the app does not have the surface and is not meant to (platform-only).
- `?` means unknown: either no changelog mention, or the mention is too vague to
  place. These are the review's worklist.
- A Web cell that says `yes`, `partial` or `no` was checked against the code and
  cites a file and line. `partial` names what is missing.

## Baselines

| App | Repo | Current | Shared-design baseline (design.md line 5) | Drift |
|---|---|---|---|---|
| Desktop | satori-desktop | 0.20.0 (`4329606`) | `af938c3` | 85 commits |
| Android | satori-android | 1.8.0 (`d87235b2` = 1.4.0) | `d87235b2` | 85 commits |
| Web | satori-web | 0.11.0 | none named | core pinned to desktop `4329606` (0.20.0), 1 commit behind main |

The design doc's baseline commits are both 85 commits stale. Re-pin or drop the
pinned-snapshot framing before the review.

## Release pairing (from design.md, Releases)

The roadmap now carries a Web column (D177); this table mirrors it.

| Theme | Desktop | Android | Web |
|---|---|---|---|
| One Satori | 0.17 | 1.6.0 | n/a (pre-foundation) |
| Keep your place | 0.18 | 1.7.0 | 0.10.0 (claims it) |
| Conversations | 0.19 | 1.8.0 | 0.10.0 (claims it) |
| Photos and video | 0.20 | 1.8.0, with 0.19's | 0.10.0 and 0.11.0 (claim it) |
| Reliable relays | 0.21 | 1.10.0 | 0.12.0 (joins the trio) |
| Zaps and wallet | 0.22 | 1.11.0 | 0.13.0 |
| Relay controls and people search | 0.23 | 1.12.0 | 0.14.0 |
| Choose what you see | 0.24 | 1.13.0 | 0.15.0 |
| Recipes and Apps | 0.25 | 1.14.0 | 0.16.0 |
| New user setup | 0.26 | 1.15.0 | 0.17.0 |
| Ready for 1.0 | 0.27 | 1.16.0 | 0.18.0 |
| Release candidate | 1.0 | decided later | 1.0 with desktop |

Web's 0.10.0 and 0.11.0 claim the shared surfaces from 0.18 to 0.20. The matrix
below is where that claim is now checked surface by surface. It mostly holds; the
misses are named in each row. Four of them are not web's alone: report (NIP-56),
onboarding and blocked relays are desktop's 0.25, 0.26 and 0.23 as well (D136, D187), so
they wait for the shared release, not a web catch-up.

## Colors

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Sumi-e tokens, light + dark | 0.17 | 1.6.0 | yes | satori.css:17-33 |
| Light muted `#5C574E` | 0.17 | n/a (source) | yes | satori.css:26 |
| Dark muted `#8C8376` | 0.17 | n/a (source) | yes | satori.css:18 |
| Dark error `#DC5C43` | 0.17 | n/a (source) | yes | satori.css:18 |
| Live badge `#4CAF6A` | 0.17 | 1.6.0 | n/a (no live streams) | design.md |
| Named themes (Nord, Dracula, ...) | n/a (feature, waits) | has ~15 | n/a (light/dark only) | design.md |

## Spacing and shape

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| 4px grid, 2/4/8/12/16/20/32 | 0.17 | 1.6.0 | ? | design.md |
| Post padding 16 sides | ? | ? | ? | design.md |
| `R_MEDIA` = 12 | 0.17 | 1.6.0 | yes | satori.css:604 |
| Corner set 6/8/10-12/14 | ? | ? | partial (12 media/cards, 8 buttons) | satori.css:453,604 |

## Type

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Inter bundled, default | 0.17 | ? | yes | satori.css:8-11 |
| Source Serif 4 for article titles | 0.17 | ? | yes | satori.css:12,717 |
| Body size 15 (desktop) / 16 (Android) | 0.17 | 1.6.0 | partial (`--body` var, ratio-based) | satori.css:61,200 |
| Opened post 18 / 19 | 0.17 | 1.6.0 | yes (ratio 1.19) | satori.css:211 |
| Article body 16 / 17 | 0.17 | 1.6.0 | ? | design.md |
| Author name 14 / 15 | 0.17 | 1.6.0 | yes (ratio 0.94) | satori.css:206 |
| Nothing under 12 (desktop) | 0.17 | n/a | yes | satori.css:108 |
| 11sp labels to 12sp | n/a | 1.6.0 | n/a | design.md |
| Serif accent retired to Inter italic | 0.17 | n/a | yes | satori.css:9 |

## Words

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Sentence case everywhere | 0.17 | 1.6.0 | yes (no Title Case found) | grep clean |
| "Repost" not "boost" | 0.17 | ? | yes | pages/actions.rs:186 |
| Post vs note wording | 0.17 | 1.6.0 | ? | design.md |
| Messages as sentences, no jargon | 0.17 | 1.6.0 (model) | yes | render.rs:415 |
| No em/en dashes | 0.17 | 1.6.0 | yes (grep clean) | src/ |
| One word per thing (Nav table) | 0.17 | 1.6.0 | ? | design.md |

## Posts

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Header: avatar, name, NIP-05, time, ⋮ | 0.17 | 1.6.0 | partial (verified tick, no NIP-05 text) | pages/post.rs:135-150 |
| Menu items + order | 0.17 | 1.6.0 | partial (no Report; order differs) | pages/post_menu.rs:75-123 |
| Right-click menu (desktop) / long-press (Android) | 0.17 | 1.6.0 | yes | pages/post.rs:127-128 |
| Five buttons: reply, react, zap, repost, add-to-list | 0.17 | ? | yes | pages/actions.rs:133-203 |
| Repost menu (Repost / Quote) | 0.17 | ? | yes | pages/actions.rs:183-189 |
| Reply count only count shown | 0.17 | 1.6.0 | yes | pages/actions.rs:142-144 |
| Chevron for reactions/zaps/reposts | 0.17 | ? | yes | pages/post_menu.rs:323-330 |
| React: 17 default, click to toggle | ? | 1.6.0 | yes | pages/actions.rs:32-50,220-233 |
| Zap shortcut (desktop right-click / Android long-press) | 0.17 | ? | ? | design.md |
| "Replying to" line in feeds | ? | ? | yes | pages/post.rs:153-155 |
| Thread rail, dashed top on branch | 0.19 | 1.8.0 | yes | pages/thread.rs:298-309 |
| Long posts: ~12 lines + "Show more" | ? (#97) | ? | yes | cards.rs:30,128-136 |

## Home

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Source picker (Follows, hashtag, relay) | 0.18 | 1.6.0 | yes | pages/home.rs:1-6 |
| Source picker: Extended, lists, hashtag sets | ? (#95, 0.24) | ? | ? | design.md |
| Type filter All/Notes/Articles/Photos/Videos/Polls | 0.18 | 1.6.0 | yes (relays greyed) | pages/home.rs:44-63,400-405 |
| Polls: zap polls (kind 6969) | n/a (excluded) | included | ? | design.md |
| New posts pill "↑ 3 new posts" | 0.18 | 1.7.0? | yes | pages/home.rs:537-556 |
| Pill hide menu (until restart / forever) | 0.18 | 1.6.0 | yes | pages/settings.rs:446-451 |
| Back to top | 0.18 (round button) | 1.7.0 (pill) | yes (round; hidden on Home narrow) | shell.rs:367-370, satori.css:914 |
| Columns | 0.18 (desktop-only) | n/a | yes | pages/columns.rs:1-3,289 |

## Navigation

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Your menu (avatar, top left) | 0.17 | 1.6.0 | yes | shell.rs:1-3 |
| Menu contents + order | 0.17 | 1.6.0 | ? | design.md |
| Switch account | n/a | 1.6.0 | n/a | design.md |
| Settings sections (Account/Feed/Relays/Wallet/Appearance/Privacy/About) | 0.17 | 1.6.0 | partial (Feed/Posting/Relays/Wallet/Appearance/Privacy/Data; no Account) | pages/settings_tabs.rs:1-4 |
| Home / Search / New post / Notifications placement | 0.18 | 1.6.0 | yes | shell.rs:1-3 |
| Messages | n/a | tab 5 | yes (DMs) | pages/messages.rs |

## Threads

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| One scrolling list (earlier, opened, replies) | 0.19 | 1.8.0 | yes | pages/thread.rs:86-128 |
| "3 earlier posts" collapse | 0.19 | 1.8.0 | yes | pages/thread.rs:92-100 |
| Nest to depth 3, rail | 0.19 | 1.8.0 | yes | pages/thread.rs:37,298-309 |
| Deeper replies fold ("4 more replies") | 0.19 | 1.8.0 | yes | pages/thread.rs:273-289 |
| Out-of-network / spam replies sink | 0.19 | 1.8.0 | yes | pages/thread.rs:147-151,239-265 |
| Reply box pinned to bottom | 0.19 | ? | yes | pages/thread.rs:313-326 |
| Article comments same shape | 0.19 | 1.8.0 | partial (comments path, no "Comments" heading with number) | pages/thread.rs:74-80 |

## Media

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Images rounded 12, uncropped when opened | 0.20 | 1.8.0 | yes | satori.css:604,608 |
| Tall images limited + "how much is hidden" | 0.20 | 1.8.0 | yes | satori.css:956-958 |
| Video controls over the video, fade after 2s | 0.20 | 1.8.0 | partial (YouTube facade; no 2s fade found) | media.rs:340-342 |
| Fixed video size while loading | 0.20 | 1.8.0 | yes (aspect-ratio 16/9) | satori.css:803-804 |
| ALT badge opens description | ? | 1.8.0 | yes | media.rs:269-273 |

## Zaps and wallet

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| One zap sheet with Lightning, Scruple and Other tabs | 0.22 | 1.11.0 | no (0.13.0, without Scruple) | views/zap.rs |
| Saved amounts with messages, edited in the sheet | 0.22 | 1.11.0 | no (0.13.0) | views/zap.rs |
| Asks before a large zap | 0.22 | 1.11.0 | no (0.13.0) | views/zap.rs |
| Wallet page with a tab for each wallet | 0.22 | 1.11.0 | no (0.13.0) | views/wallet.rs |
| Scruple wallet: create, import, send, receive, history | 0.22 | 1.11.0 | no (later) | views/scruple.rs |
| Lightning send, receive and history | no | 1.11.0 | no | satori-desktop#152 |
| Scruple zaps in notifications | 0.22 | 1.11.0 | no (later) | views/notifications.rs |

## Payment targets

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Profile: Lightning row + three columns | 0.17.1 | 1.6.1 | yes | pages/profile.rs:96,142-162 |
| Card: name, ticker, QR, Copy, Open in wallet | 0.17.1 | 1.6.1 | yes | payto.rs:1-4 |
| Names and tickers table | 0.17.1 | 1.6.1 | yes (via core) | core/nip/payto.rs:78 |
| Marks (crypto icons, zap bolt, Scruple ℈) | 0.17.1 | 1.6.1 | yes | payto.rs:16,29 |
| Testnet labels (desktop) / blocks (Android) | 0.17.1 | 1.6.1 | yes (via core) | payto.rs:72-76, core/nip/payto.rs:144-165 |
| Scruple Bech32m validation, drop bad | 0.17.1 | 1.6.1 | yes (via core) | core/nip/payto.rs:144-165 |

## Relays, search and reports

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Blocked relays screen | ? (#114, 0.23) | has | no (not found) | grep clean |
| Search relays screen | ? (#115, 0.23) | has | partial (setting only) | pages/settings_tabs.rs:576 |
| Report dialog (NIP-56 reasons) | ? (#118, 0.25) | ? | no (not found) | grep clean |

## Onboarding

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Relays, profile, topics, suggestions, first post | ? (#119, 0.26) | has | no (not found) | grep clean |
| No account creation in-app (signer app) | ? | ? | yes (NIP-07 / bunker) | pages/login.rs |
| Suggested accounts chosen by maintainer | ? | ? | n/a (no onboarding) | design.md |
| Ask before publishing relay list | ? | ? | no (not found) | grep clean |

## States, dialogs and messages

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Loading: quiet text, no spinner over content | ? | ? | yes | render.rs:394-406 |
| Empty: one sentence + the action | ? | ? | yes | pages/thread.rs:173 |
| Errors: what + what to do, Retry | ? | ? | yes | pages/thread.rs:159-164 |
| Post-action message + Undo | ? | 1.6.0 (snackbar) | partial (no "Posted to N relays") | pages/post_menu.rs:274-292 |
| Dialog shape (title, buttons right, main last) | ? | ? | yes | render.rs:368-379 |

## Accessibility

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Large text, nothing clips | ? | ? | ? | design.md |
| Screen readers: names, alt, button state | ? | ? | yes | pages/actions.rs:129-233 |
| Reduced motion | ? | ? | yes | satori.css:482,908,1154 |
| Contrast WCAG AA on washi + panel | ? | ? | yes (tokens match checked values) | satori.css:17-33 |
| Keyboard reachable + visible focus (desktop) | ? | n/a | ? | design.md |

## Cross-cutting: shared core

| Surface | Desktop | Android | Web | Evidence |
|---|---|---|---|---|
| Nostr domain layer | `crates/core` | Kotlin (independent) | `satori-core` (git pin) | Cargo.toml |
| `browser` feature (NIP-07) | not built | n/a | built | D155 |
| NIP-17 DMs | n/a | has | has | D155 |
| Tor transport | n/a (no Tor) | has | has | D155, #135 |
| Core pin policy | source of truth | n/a | pin = desktop commit | needs a rule |

## What filling the Web column found

Web's claim to have caught up to 0.18-0.20 mostly holds. Of the shared surfaces
that are meant to exist in all three apps, the web column is `yes` for the large
majority. The real gaps, in order of weight:

1. **Onboarding is absent.** No relays/profile/topics/suggestions/first-post flow
   and no "ask before publishing a relay list". Desktop builds this in 0.26, so
   this may just be "not yet", but nothing says so.
2. **Report dialog is absent** (NIP-56). Desktop plans it for 0.25; Android has no
   clear row either.
3. **Blocked relays screen is absent**; search relays is a setting, not a screen.
   Desktop plans both for 0.23.
4. **The post menu has no Report item**, and its order differs from design.md
   (mute thread before pin/delete).
5. **Settings has no Account section**; it uses Posting and Data instead.
6. **Smaller wording/shape misses**: the header shows a verified tick but not the
   NIP-05 address text; article comments have no "Comments" heading with a count;
   video controls do not visibly fade after two seconds; no "Posted to N relays"
   count.

None of these look like a hypermedia constraint. They read as "0.11.0 stopped just
short", which is exactly what a matrix is for.

## Still unknown (the Desktop and Android columns)

The Web column is now evidence-backed. Desktop and Android are still changelog
claims. The `?` cells there are the review's remaining worklist: the sections
`design.md` describes in prose but never assigned a release (spacing grid, article
body size, dialog shape, accessibility, several Posts rows) have no anchor in
either changelog, so no one can currently say when they shipped.

## Open questions for the maintainer

- Is web in scope for this review, or does it stay mid-catch-up and out?
- Should this file live here, or in a neutral place both other repos link to?
- Is the review scoped to one release trio (e.g. 0.21 / 1.10.0 / web), or the
  whole unification to date?
- Do we want a mechanical checker for the grep-able rows (tokens, words, type),
  or is a human pass enough for v1?
