# Satori design

One design for Satori on desktop, Android and the web, so someone who uses more than one feels at home in each (D138, D155, #126). It covers look and feel only, not features. Change it here first, then in each app.

Neither app is the reference. Each decision below comes from how both apps look, work and feel today: desktop at `af938c3`, Android at `d87235b2` (1.4.0). Layouts can differ by platform. Desktop keeps several columns, hover, right-click and keyboard shortcuts, and Android keeps its tabs and side menu. Every element should still be recognizable in both.

Each section ends with what changes. Desktop changes ship in 0.17 (#127) unless another issue is named, and Android's in 1.6.0 (satori-android#61).

## Releases

Desktop and Android release in pairs until both apps look, feel and work much the same (D154). Each pair shares a theme and ships the same shared changes, ideally within about a week. Platform-only work rides along with whichever pair fits and never holds the other app back. Android may ship a change early when it is catching up to this design; when both apps change, the pair ships it together. Each app keeps its own version numbers, and each milestone names its partner.

The web app joins the same pairs from Reliable relays on (D155, D177). Until then it catches up on its own: 0.10.0 and 0.11.0 claim the shared changes from 0.18 to 0.20, and where those claims still fall short is checked surface by surface in `docs/parity.md`. From 0.21 a pair has three members, and a shared change ships in all three or names the app it waits for.

Inside a trio the work has one order. A change that touches `satori-core` lands in desktop first, because desktop owns the core; web, which pins the core to a commit on desktop's main (D155), moves its pin to that change and then ships its pages; Android shares no code with either, so it reimplements the same behavior in Kotlin alongside, never behind web. That is a build order within one theme, not a ship order: the trio is one theme released close together, and no app is first.

| Theme | Desktop | Android | Web |
|---|---|---|---|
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
| Release candidate | 1.0 | Decided later | 1.0 with desktop |

**Shared:** everything the apps have works and reads the same. **Platform-only, on purpose:** Android's direct messages, group chats, several accounts, anonymous mode, Tor, live streams and proof of work mining (D126, D138, D149); desktop's columns (D131), and desktop's round back-to-top button (D161); web's NIP-07 sign-in, direct messages, the Tor hidden service and the private local relay (D155).

## Colors

Both apps use the sumi-e palette: ink on washi paper, with vermilion for moments that matter (a like, a zap, a destructive action). Desktop's tokens are in `crates/app-gpui/src/theme.rs`, Android's in `ui/theme/SatoriPalette.kt`.

| Token | Dark | Light | Used for |
|---|---|---|---|
| washi (background) | `#15140F` | `#E3DAC4` | The page |
| panel | `#1E1C16` | `#D9CFB5` | Cards, sheets, menus |
| hairline | `#322E25` | `#C9BD9F` | Borders and separators |
| ink | `#E9E3D6` | `#191714` | Text |
| muted | `#8C8376` | `#5C574E` | Secondary text, idle icons |
| vermilion | `#DF6A4F` | `#B23A26` | Liked, zapped, destructive |
| ok | `#8A9A7B` | `#6F7D5E` | Success |
| warn | `#CFA14E` | `#9A7320` | In progress, caution |
| error | `#DC5C43` | `#9E2B1C` | Errors |

- **Muted and error follow Android.** Desktop's light muted (`#6E695F`) is 3.5:1 on panels, below WCAG AA. Android's darker value is 4.6:1 there. Desktop's dark muted and dark error are a shade under Android's, which pass AA on both surfaces.
- **Live** (`#4CAF6A`, live streams) is desktop's only extra token. Android's live badge uses its own green. Both use this value.
- **Themes:** Android also has about 15 named themes (Nord, Dracula, Gruvbox and others) and a custom one. Desktop has only Satori's light and dark. Satori stays the default in both. Named themes on desktop are a feature, so they wait (D138).

**Changes.** Desktop: light muted to `#5C574E`, dark muted to `#8C8376`, dark error to `#DC5C43`. Android: live badge to `#4CAF6A`.

## Spacing and shape

Both apps use a 4px grid: 2, 4, 8, 12, 16, 20 and 32. Posts have 16 on each side in both. Desktop has 12 above and below each post and Android less, because a phone shows fewer posts at once. That difference stays. Corners are 6 for quotes and code, 8 for inputs, buttons and small menus, 10 to 12 for media and cards, and 14 for sheets and dialogs. They already match closely. Android's `medium` and `large` shapes are 12, and desktop's media corner is 10. Media corners become 12 in both.

**Changes.** Desktop: `R_MEDIA` to 12.

## Type

Both apps use **Inter** for everything except article titles, which use **Source Serif 4**. Both fonts ship inside the app, so text never depends on what's installed. Desktop keeps the font setting (D123), so a reader can pick another face.

Sizes are set as a body size per platform, with every role a fixed ratio of it. A phone is read closer than a monitor, so Android's body is 16 and desktop's is 15. Desktop stays a little denser.

| Role | Ratio | Android | Desktop | Weight |
|---|---|---|---|---|
| Body (posts, replies, composer) | 1 | 16 on 23 | 15 on 22 | Regular |
| Opened post in a thread | 1.19 | 19 on 27 | 18 on 26 | Regular |
| Article title | 1.31 | 21, Source Serif 4 | 20, Source Serif 4 | SemiBold |
| Article body | 1.06 | 17 | 16 | Regular |
| Author name | 0.94 | 15 | 14 | SemiBold |
| Quoted post | 0.94 | 15 on 21 | 14 on 20 | Regular |
| Interface (times, meta, menus) | 0.81 to 0.88 | 13 to 14 | 13 | Regular or Medium |
| Small (badges, counts) | 0.75 to 0.81 | 12 to 13 | 12 | Medium |

- **Nothing under 12** on desktop: GPUI's grayscale antialiasing makes smaller text mushy. Android's 11sp labels move to 12sp so the scales match.
- **Large text:** Android adds 2sp to every role. Desktop's text size setting scales the reading roles (body, opened post, quotes, articles) and leaves interface sizes fixed, so fixed-height rows never clip. Both are kept.
- **The serif accent:** desktop sets the parent's line in a reply, and a few quiet labels, in serif italic. Android uses Inter there. Both use Inter italic, since one serif face is enough.

**Changes.** Desktop: bundle Inter and Source Serif 4 and make them the defaults (replacing Adwaita Sans and C059), post bodies stay at 15 (they already were), article bodies 15 to 16, the opened post 18, author names 13 to 14, the reply line in Inter italic. Android: 11sp labels to 12sp.

## Words

- **Sentence case everywhere**, in buttons, menus, titles and settings: "Copy note ID", "Send zap", "Muted words". Android uses Title Case in many places today.
- **Repost, not boost.** "Alice reposted", "Repost", "Undo repost". Desktop says "boosted" today.
- **Note or post?** "Post" for the thing you write and read ("New post", "Copy post ID"). "Note" only where Nostr's own term matters, such as a `nevent` or "kind 1 note" in settings.
- **Say what happened and what to do**, without blame or jargon: "The signer declined, so nothing was sent." Android's action messages are the model. Desktop's lowercase whispers ("zap didn't go through: …") become sentences.
- **No em or en dashes** in either app's copy. Use a comma, a period or a middot (`·`).
- **One word per thing.** Both apps use the same names for the same screens and actions. The table in Navigation is the list to check against.

**Changes.** Desktop: "boosted" to "reposted", whispers into sentences, post wording. Android: Title Case to sentence case, post wording. Both: check every label against this section.

## Posts

### Header

Avatar, name, NIP-05 or short key, and time, then a ⋮ button at the end. The menu holds: Copy text, Copy post ID, Copy link, Share (Android), Copy JSON, Mute thread, Mute author, Pin to profile (own posts), Delete (own posts), Report (#118). Verified and proof-of-work badges sit after the name in both.

- **Desktop** opens the same menu with right-click anywhere on the post, and the ⋮ button appears on hover and when the post has keyboard focus. Its copy icon goes into the menu.
- **Android** keeps the ⋮ button always visible.

**Changes.** Desktop: ⋮ menu and right-click, badges. Android: menu order and wording as above.

### Buttons under posts

Five buttons in this order: **reply, react, zap, repost, add to list**. Repost opens a small menu with Repost (or Undo repost) and Quote. Only the reply count shows next to its button (satori-android#38). Other counts are behind the chevron at the end, which opens the reactions, zaps and reposts list.

- **React** works the same in both apps: a click or tap opens the reactions (the same 17 by default), and picking yours again takes it back. A long-press on Android, or a right-click on desktop, likes straight away. The button shows the reaction you sent.
- **Desktop** keeps its zap shortcut: hold or right-click zap for the amount sheet.
- **Android** keeps long-press for the same things.

**Changes.** Desktop: merge repost and quote into one button with a menu, hide counts other than replies, add the chevron (D147), and turn the bookmark into Add to list (D148). Android: none beyond the menu wording.

### Reply context

- **In feeds:** "Replying to Alice" (and "and 2 others") above the post, in muted Inter. Clicking a name opens the profile, clicking the line opens the parent.
- **In threads:** the rail connects a reply to its parent, so the "Replying to" line is left out. When the parent isn't the post directly above (a branch, an expanded subtree), the rail's top is dashed, as Android draws it.
- Desktop's ↳ glyph and the parent's quoted line in italics go. A post's own text is the focus.
- **In notifications:** "On your post" or "On Alice's post" in muted text, with the post's words beneath, since they say which post the notification is about.

**Changes.** Desktop: "Replying to" line in feeds, rail and dashed top in threads.

### Long posts

Feeds show a long post up to about 12 lines, then fade into a "Show more" button that expands it in place. Threads show the opened post in full. Android currently shows every post in full, and desktop limits images but not text. #97 implements this on desktop, and Android adopts the same rule.

## Home

Both apps choose the feed's **source** (Follows, Extended, a list, a hashtag set or a relay) and its **type** (All, Notes, Articles, Photos, Videos, Polls) at the top of the feed. The choices sit at the top because a sidebar has no room for long names like a list's or a relay's (D161). Relays can't be filtered by type yet, so desktop greys the type control out there and Android hides it.

- **Android:** the header holds your avatar (D143), the source picker and the network count. The types are tabs under it, as on desktop, in text and drawn like a profile's (D179). The row scrolls away with the posts and comes back on scrolling up, at the top, and when the source or type changes, since a phone has less height to spare. It scrolls sideways when the labels don't fit. Relay feeds have no row, because their own bar is already there. Swiping sideways on the timeline moves to the next or previous type, and from the last one round to All. Picture galleries keep their own swipes, and on All, swiping right opens the side menu. Android calls the Notes type "Posts".
- **Desktop:** the source's name is the feed's title, with a menu, and the types are tabs under it, drawn like a profile's tabs, since a desktop window has room to show all six (D162). In columns mode the title is the column's header and the tabs sit under it, as icons when the column is narrow, so every column has its own source and type. The source menu lists Follows, the hashtags and relays picked before, and fields for a new hashtag or relay. Switching back to a source or type returns to where you were. The type pages replace Browse, which left the sidebar in 0.18. The header ships in 0.18 with Follows, relays and single hashtags (#129, D160, D161). Lists, Extended and hashtag sets follow with #95 in 0.23. Desktop's Polls type leaves out zap polls (kind 6969) until it can draw them; Android includes them.

### New posts

New posts never move what the reader is looking at: they load above, and scrolling up reaches them. A pill at the top center says "↑ 3 new posts". Clicking it jumps to the newest post and clears the count, and scrolling up to the top clears it too. On Android posts that arrive while the reader is at the very top show at once; desktop keeps them behind the pill there too, since a desktop feed often sits open while the reader looks elsewhere, and should not change without a sign (D164). Android's long-press menu, "Hide until restart" and "Hide forever", is a right-click on desktop, and Settings, Feed brings the pill back ("Hide the new posts button"). If more posts arrived than one load shows, the timeline starts again from the newest when the reader clicks the pill or reaches the top, never while they read. Desktop shipped this in 0.18 (#94, D159).

### Missing posts

When no relay answers for part of the timeline, a row marks the spot: "Some posts may be missing here." with a **Load missing posts** action, above the first post older than the gap. While it loads it says "Loading missing posts…", and if that fails, "The relays didn't answer." with **Try again**. At the end of the timeline it takes the place of "Caught up." The app never claims the timeline is complete. Loaded posts start where the row was, and the new posts pill doesn't count them. Desktop has this from 0.21 (#105, D183); Android's is satori-android#28.

### Back to top

Each app does this its own way, on purpose (D161).

- **Android:** threads, articles and profiles show a "Back to top" pill at the top center while the reader scrolls up and isn't at the top. Clicking it scrolls to the top and hides it. Re-tapping the Home tab scrolls the feed to the top.
- **Desktop:** every feed, thread, article, profile and notifications page has a round button with an up arrow at the bottom right, shown once the reader is a few posts down. Clicking it scrolls to the top. A fixed corner is easier to reach with a mouse, and scrolling up with a wheel doesn't mean "take me back" the way a flick does. It never meets the new posts pill, which sits at the top. Clicking Home while Home is showing, or the Home key, also scrolls to the top (#101, D158, D161).

## Navigation

Where both apps have an item, it has the same name, icon and place in the order.

**Your menu** (D143): your avatar opens one menu with everything about you, in the same place in both apps, at the top left. It holds Profile, Bookmarks, Lists, Drafts, Wallet, Relays and Settings, with Settings last after a separator. Android adds Switch account. Search stays next to Home, because it finds things rather than being about you.

| Item | Desktop | Android |
|---|---|---|
| Source and type | Feed title and tabs (0.18, #129) | Home header |
| Home | Sidebar, except in columns mode (D169) | Tab 1 |
| Search | Sidebar | Tab 2 |
| New post | Sidebar, bottom, vermilion | Tab 3, vermilion |
| Notifications | Sidebar | Tab 4 |
| Messages | Not in desktop (D138) | Tab 5 |
| Your menu (your avatar) | Sidebar, top | Home header, left, in place of the side menu button |
| Profile, Bookmarks, Lists, Drafts, Wallet, Relays, Settings | Your menu | Your menu |
| Switch account | Not in desktop (D138) | Your menu |

Desktop's settings sections follow the side menu's groups and names: **Account** (profile, keys, signer), **Feed** (content, filters, muted), **Relays**, **Wallet**, **Appearance** (theme, text), **Privacy**, **About**. Each app leaves out the groups it has no features for.

**Changes.** Desktop: New post at the bottom, settings regrouped, and Settings, Wallet and Relays move into your menu, so Settings leaves the sidebar. Android: your avatar in the Home header opens your menu, which on Android is the side menu, holding the items above in the same order, then Switch account, Tor and Sign out. Android's other settings moved to a Settings screen grouped as above. In 0.18 desktop's type tabs take over from Browse, which leaves the sidebar (D161).

## Threads

One scrolling list in both apps:

1. **Earlier posts**, collapsed to a "3 earlier posts" line when there are more than two. Opening them doesn't move the reader.
2. **The opened post**, in full, at the opened post size, with its buttons and the full time and client.
3. **Replies**, nested to depth 3 with a rail on the left. Deeper replies fold behind a "4 more replies" line that expands in place, keeping the reader's place. Replies from outside the reader's network, and spam, sink below the rest behind a collapsed line.
4. **A reply box**, pinned to the bottom of the thread, that always replies to the opened post. To reply to a reply, use that reply's button.

If a reply was opened, it starts at the top of the screen with earlier posts above it. Loading replies never moves what the reader is looking at. Desktop's thread pane builds this in #100, folding in #102 (D168) and the reply box in #145 (D167). An article's comments look and work the same, under a "Comments" heading with their number.

## Media

- **Images:** rounded 12, never cropped to a fixed shape in the opened post. Feeds limit very tall images and say how much is hidden (#98).
- **Video:** the play button, time and controls sit over the video, and fade after two seconds of playing. Both apps keep a video's size fixed while it loads (#113). Desktop moved its controls from under the video in 0.20 (#99): they show while the pointer moves over a playing video, and its full screen keeps the video playing where it was.
- **Alt text:** an "ALT" badge on images that have it, which opens the description.

## Zaps and wallets

One sheet for every way to pay someone. Android has it first, in 1.11.0, and ships without waiting. Desktop 0.22 brings all of it (D188). Web 0.13.0 brings all of it too (D189), with the wallet kept on your server, so its words say "this server" where the others say "this computer" or "this phone".

- **The word is "Zap"**, for Lightning and for Scruple. Paying a payment target is "Pay", because Satori can't see it happen.
- **Tabs:** Lightning, Scruple and Other, showing only the ones this person can take. With one, there are no tabs. The first that can be used right away opens first.
- **The sheet:** who gets it, the tabs, the amount as a large number in the zap color that you can tap to type in, saved amounts with a pencil to edit them, a message with who can see the zap under it, and one button that says what it does: "Zap 10,000 grains". The balance and the fee sit under the button. Tapping the balance opens that wallet.
- **Units:** sats for Lightning and grains for Scruple, with the XSL amount in small text. Never add the two together, and give each its own row in notifications.
- **Other:** the person's payment targets as a list. One opens inside the sheet with its QR code. A Scruple address is called "Scruple on-chain" here, so it isn't mistaken for the Scruple tab.
- **Without a wallet:** the tab says what is missing and has one button to set it up.
- **The wallet screen:** Lightning (NWC) and Scruple can both be connected, with a tab each. Scruple has its balance, Send, Receive, recent payments and its settings.
- **While it sends:** the sheet closes and the post's bolt pulses. It turns vermilion once the zap is sent. A zap that fails says why in a message. One that was paid but not delivered stays in the wallet's recent payments, where it can be sent again without paying twice.
- **Large zaps:** above 10,000 sats or 1,000,000 grains, the sheet asks once more.
- **In your menu:** the row says Wallet, with no balance.
- **Setting up Scruple:** create a wallet or import 24 words, on one screen laid out like the NWC one. The words are hidden until asked for, and a reminder stays until they're saved. Always say who holds the money, that it's experimental, and that the words belong in one app at a time.

## Payment targets

Someone's NIP-A3 payment targets (kind 10133) are their other ways to be paid, beside the zap address.

- **On a profile:** a Lightning target shows as its own row with its address, unless it is the profile's `lud16`, which the zap address row already shows. The rest sit in three columns, each a mark and a name, such as Bitcoin or Scruple. In the zap sheet they are the Other tab.
- **The card:** clicking or tapping a target opens a card with its name and ticker, a QR code of the bare address with no amount, the address with Copy, and "Open in wallet". Desktop shows "Open in wallet" only when something can open the address. The Flatpak always shows it and lets the system's app chooser decide.
- **Names and tickers:** both apps use the same table. Lightning, Silent Payments and DNS Address have no ticker, since L-BTC is Liquid's ticker and a Lightning payment is plain BTC. Scruple is "Scruple · XSL", and `xsl` means `scruple`.
- **Marks:** coins use the spothq/cryptocurrency-icons marks (CC0), Lightning uses the zap bolt, and Scruple uses its ℈ mark without the disc (MIT). Payment apps get a two-letter lettermark, because their logos are trademarks.
- **Test networks:** Android won't publish a testnet address. Desktop has no editor, so it labels other clients' testnet targets "Testnet" or "Devnet" in the warn color: Bitcoin `tb1`, `bcrt1`, `tsp1` and base58 `m`, `n` or `2`, and Scruple `txsl1` and `dxsl1`. A Scruple address that fails its Bech32m checksum isn't shown at all, since paying a typo loses the coins.

**Changes.** Desktop: the card, Scruple and the profile layout ship in 0.17.1 (#138, #139). Android: Scruple and the `lud16` rule ship in 1.6.1 (satori-android#79).

## Relays, search and reports

Android already has blocked relays, search relays and their screens. Desktop's (#114, #115) start from Android's screens and words, laid out for a wider window. Report (#118) is new in both: one dialog with the NIP-56 reasons in plain words ("Spam", "Impersonation", "Illegal content", "Nudity or sexual content", "Something else"), an optional note, and a clear line about who will see it.

## Onboarding

Desktop mirrors Android's flow (D138): relays, profile, topics, suggested accounts, then a first post. Accounts are created in a signer app, never in Satori (D17), so desktop starts with signing in. The project chooses the suggested accounts (#109): the maintainer reviews the list each release, and anyone listed can ask to be removed by opening an issue. Android also suggests people who posted in the last 20 minutes, and desktop filters them for spam before showing them. Both apps ask before publishing a relay list during onboarding, and neither requires a minimum number of follows (D152); Android changes to match. Desktop's content step becomes Android's topics step: pick hashtags to follow, saved as a hashtag set (#96). #119 and #96 build this in 0.25.

## States, dialogs and messages

- **Loading:** a quiet line of text where the content will be ("Loading replies…"), never a spinner over content that's already there.
- **Empty:** one sentence saying what will appear and, if there's one, the action that fills it: "No replies yet. Be the first."
- **Errors:** what happened and what to do, with a Retry button when retrying can help. Never a raw error code alone. A detail line can follow in muted text.
- **Messages after an action** ("Copied", "Posted to 5 relays", "Zap didn't go through, because…"): Android's snackbar, and desktop's whisper. Same words, and an Undo button where the action can be undone.
- **Dialogs:** a title that's a question or a plain name, one or two sentences, and the buttons on the right with the main one last. Destructive buttons are vermilion and say what they do ("Delete post", not "OK").

## Accessibility

Every decision above is checked for:

- **Large text:** Android's large text and desktop's text size, at their largest. Nothing clips or overlaps.
- **Screen readers:** every button has a name, every image its alt text or a description, and the post's buttons say their state ("Liked", "Reposted").
- **Reduced motion:** no pulsing or sliding when it's on. The zap's in-flight state stays steady instead.
- **Contrast:** text meets WCAG AA (4.5:1) on both washi and panel, in light and dark.
- **Keyboard (desktop):** everything reachable and visible when focused.
