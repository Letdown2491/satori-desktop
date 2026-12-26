# Changelog

Releases are tagged; the CI builds the deb, rpm, apk, and flatpak from the
tag. Notes are written here first: at tagging, the new version's paragraph
becomes the `<release>` entry in
`packaging/io.github.Letdown2491.satori.metainfo.xml` (Keep this source of
truth, not the other way around).

## Unreleased

## 0.22.0 - 2026-12-25

A new zap window. It shows every way you can pay someone, in tabs: Lightning, Scruple eCash and their other payment addresses. The amount is large and easy to change, your saved amounts can each carry a message, and you can edit them right there. Under the message it says who can see the zap. Satori asks once more before a large one. If you haven't connected a wallet, the bolt now opens this window and offers to set one up.

Scruple eCash. Satori can hold a small Scruple wallet and use it to zap people who take Scruple, and to be zapped even while you're offline. Create a wallet, or import one with its 24 words. You can also send and receive on-chain or as eCash, and see your recent payments. It's experimental, so keep only what you can afford to lose, and use your 24 words in one app at a time.

A new Wallet page, with a tab for Lightning and one for Scruple. When a zap fails, the message says why in plain words, fits a narrow window and stays long enough to read (#152).

## 0.21.2 - 2026-12-24

If you paste your private key (nsec) into search by mistake, Satori now stops and warns you. Before, it sent the key to your relays as a search when you pressed Enter. The post editor and the zap window already blocked a pasted key, and now also catch one in the middle of other text. If you've ever searched for your real key, treat it as exposed.

## 0.21.1 - 2026-12-24

Videos you upload lose private details in a few places 0.21.0 missed: file paths and unknown data deep inside MP4 and MOV files, and leftover data in the kind screen recorders make. If Satori can't tell where a video's pictures and sound are, it doesn't upload it, and says so. WebM and MKV videos still go up as they are, and files you've already uploaded don't change (#150).

## 0.21.0 - 2026-12-23

Pictures and videos no longer carry private details when you upload them. Phones often record where and when they were taken and on what device, and Satori sent all of that to your media server, where anyone with the file could read it. Now it removes them first from JPEG, PNG, WebP and GIF pictures and MP4 and MOV videos in posts, articles and your profile, without lowering the quality, and photos taken upright stay upright. That includes the GPS tracks and subtitles in which action cameras, dashcams and drones record positions, and the camera's name. Any subtitles in a video go too. HDR photos are sent in standard range. A file it can't clean isn't uploaded, and Satori says so. WebM and MKV videos aren't cleaned yet (#150).

Pictures linked with a `blossom:` address now show in posts and the lightbox, instead of a long line of text. These links name a file rather than a website, so Satori looks for it on the servers the link suggests, then on the poster's own, and only shows a file that is exactly the one named (#151).

Your timeline no longer skips posts without telling you. After time offline, or when a relay was slow or down, a stretch of posts could go missing between two others, with nothing to show for it. Satori now remembers which periods each relay has answered for. It asks about the rest before showing them, and again after your computer wakes or gets back online. Where no relay answers, a "Load missing posts" row marks the spot so you can try again. The first scroll through older posts after this update asks for more than usual, since nothing is on record yet (#105).

Notifications open with the newest on top right away. Before, the page showed older ones first and put the new ones in place a few seconds later. Reposts, and reactions if you turned them on, now light the dot as they arrive.

Fixes: large photos taken upright on a phone no longer lie on their side in posts, profile pictures and the lightbox.

## 0.20.0 - 2026-12-16

Attestations. When someone vouches for a post or a person, or disputes one, Satori now shows it: who said it, what they said (valid, invalid, revoked or still checking), for how long it holds, and their reason, under the post they mean. Each one says it is the issuer's claim and that Satori hasn't checked it, with a chip saying whether they're in your network or outside it (people you follow get no chip, since the Follow button already says so). Profiles list what people say about that person, those in your network first, including attestations about their profile and withdrawals that name nothing, as the draft NIP allows. They show in the All timeline and on profiles, and Settings, Content can hide them.

Vouching. A profile's Vouch button lets you vouch for someone, with an optional reason. You can later withdraw it, or say their key was compromised, which asks you to confirm first because apps like Nevermore warn that person's followers. Each one replaces the last, so everyone who saw your vouch sees the change, and the profile shows your current word on them first. Vouches follow the draft Attestation NIP, so Attestr, Amethyst, Ditto, Feather and Nevermore read them. Settings, Trust can also use Attestr's relay, which collects attestations from public relays: profiles look there too and your vouches go there as well. It's off by default, since each profile you open would tell that relay whose attestations you're looking at.

Pictures and videos in their real shape. They're no longer cropped or padded with bars, and they fit the column they're in, narrow or wide. Small pictures stay their own size. In feeds, a picture taller than a 3:4 portrait shows its top with a note saying how much is hidden; opening the post or the picture shows all of it. Videos keep one size from the moment they appear, and a tall video gets narrower instead of growing past the window. Photo carousels keep one size, so the arrows stay put (#98).

Proper video controls. Videos now have play and pause, the time, a bar you can click or drag to skip, sound on and off, save, full screen and close, all over the bottom of the video, out of the way until you point at it. Clicking the video plays or pauses it, and Space, `m` and `f` work from the keyboard. Full screen picks up right where the video was and goes back to the post still playing; there the arrows skip 5 seconds. Open in browser is in the video's right-click menu (#99).

Saving pictures and videos. Right-click a picture or video for Save image or Save video, or use Save in the lightbox. A picture saves its original file. A video downloads with its progress at the bottom of the window and a Stop button, and a video whose address names its hash is checked against it. A stopped or failed download never touches a file you chose to replace (#128).

Sharper pictures in the lightbox on high-resolution screens. The lightbox loads a copy sized to the window for the picture it shows, and drops it when you move on. On a 1080p screen nothing changes (#128).

Pictures from a Blossom server that went away now come back: Satori looks for the same file on the author's other media servers (NIP-B7), checks it against the hash in its address, and shows it in posts, the lightbox and profile pictures (#143).

Changed: a profile no longer says "You follow" under the name, since the Follow button already does.

Fixes: memory spikes of 3 to 4 GB when many pictures loaded at once, for example after viewing large pictures in the lightbox. Pictures now decode two at a time, and Satori keeps the smaller copy it shows, so a picture you scroll back to doesn't decode again (#106). Zap notifications name the person who zapped you, not their wallet's server ("Zapper zapped 21 sats"), and muting someone hides their zaps too. Pasting text copied in another app built like Satori, such as the Michi browser, pasted nothing, because both ran as the same process inside their Flatpak sandboxes and Satori took the copy for its own. A quoted post that can't be found now says "Post not found." instead of showing "…" forever. Opening an `naddr` link, such as an Attestr link, now asks the relay the link names and the author's relays, so posts kept only there open.

## 0.19.1 - 2026-12-12

Satori recovers from lost connections by itself. Fetches and posts could get stuck until you restarted it. After sleep, or when you change networks or turn a VPN on or off, Satori now replaces its relay connections, and your signer's and wallet's too, and sends any waiting posts right away. If no relay answers a post or a refresh, it reconnects and tries again at once, and your post still goes out only once.

Fixes: running out of open files for a moment no longer stops Satori from connecting to anything until a restart. Satori notices much sooner when a relay hangs up. A relay removed from your list and added back no longer refuses your posts. Relays are no longer skipped for 10 minutes because your own connection was down.

## 0.19.0 - 2026-12-12

Reply from the thread. A box at the bottom of every thread answers the post you opened, so you can write while you read the replies. Undo puts your words back in the box, and a reply you don't finish is kept as a draft. To answer another reply, use its own reply button, as before. Articles have the same box.

Whole conversations. Threads and articles now find replies to replies, however deep they go, and look on the author's relays too. Article comments look and work like replies in a thread: nested, with their own buttons, quotes and pictures. Replies more than three levels down wait behind a line such as "4 more replies"; click it, or press `e`, to open them in place. When a conversation is too long to load at once, "Load older replies" fetches the rest.

In columns mode the sidebar no longer has a Feed button, since all it could do was add a column. Use + to add one.

Fixes: your comments on photos, videos, polls and articles now name the post they answer, so other apps can show them in the right place; before, Satori marked them as replies to a comment. Connecting a wallet or signer whose relay address isn't secure now says what's wrong, instead of offering an "allow" button that led back to the same message. The Notifications icon is a bell again, not a hook. Undo repost now takes a repost back. Before, the menu offered it and nothing happened. Two quick changes to your follows, mutes, bookmarks or pins could lose the second one. Replies, reactions and reposts now also reach relays you run on your own network. If you follow no one, your feed is empty instead of showing every post Satori had stored. Podcast episodes show their audio link again, and all-day calendar events show their days instead of a plain post. Answering one event no longer replaces your answer to another. Search now skips relays that say they can't search.

Drafts sync more reliably. Satori could count too few relays before replacing a draft, or before deciding you have no private relays; it now counts them all. If it can't check your relays for drafts, the Drafts page says so instead of looking empty, and it now tells you when your signer or your private relay list is the problem. When a lost relay comes back, drafts sync within about a minute instead of up to 15. Relays that were down when your computer woke from sleep now reconnect; before, they could stay disconnected until you restarted Satori.

## 0.18.0 - 2026-12-10

Keep your place. New posts no longer move what you're reading. They load above you as they arrive, and a pill at the top says how many are waiting, even when you're at the top, so the feed never changes while you look away. Click it to jump to the newest, or scroll up to reach them. Right-click the pill to hide it until you restart Satori, or for good; Settings, Feed brings it back. Before, any refresh that added posts could jump the timeline.

Choose what your feed shows, as on Android. The feed's title is where its posts come from, the people you follow, a hashtag or a relay: click it to choose another. Tabs under it pick the type: All, Notes, Articles, Photos, Videos or Polls. Satori remembers your choices, and switching back to one returns you to where you were. Browse has left the sidebar, since the tabs show the same posts, and the `a` key now shows only articles in the feed you're on.

Columns work the same way. Each feed column's header is its title and tabs, and hashtag and relay columns are now feeds like any other. The + button adds a new feed column as often as you like, so you can keep Follows on All beside Follows on Articles, and a new column is briefly highlighted so you can see where it went.

Back to top everywhere. The round button at the bottom right, which feeds already had, now shows on threads, articles, profiles and relay columns too, once you're a few posts down. The Home key scrolls any page to the top.

Fixes: an edited article could show twice, once as it was and once as it is now. Satori now shows each article, and anything else its author can edit, once, as its newest version, in the place the first one held, and a repost of an edited article shows it as it is now. A repost could show a note its named author never wrote; Satori now checks the reposted note's signature and shows nothing if it doesn't match. The row under the pointer in the + menu went blank. Removing a column to the left of the focused one moved the focus to the next column over.

## 0.17.1 - 2026-12-10

Payment targets you can pay from anywhere. Clicking one of someone's other ways to pay, on their profile or in the zap sheet, opens a card with a QR code of the address, the address with a Copy button, and "Open in wallet" when your system has a wallet for it. Scan the code with your phone's wallet to pay a target your computer can't open. Right-clicking a target still copies its address.

Profiles show payment targets as Satori for Android does. An extra Lightning address gets its own row, and the rest sit in three columns, each with its coin's mark. A Lightning target that repeats the profile's zap address is left out. Before, Satori showed every Lightning target.

Scruple (XSL) is a recognized payment type, with its own mark. Satori checks Scruple addresses, so one with a typo isn't shown, and testnet and devnet addresses, for Scruple and Bitcoin alike, are labelled so nobody sends real coins to them. Lightning no longer shows a ticker, as on Android.

Fixes: payment targets changed in another app, such as Satori for Android, now show up. Satori kept the first list it saw for each person and never checked for a newer one.

## 0.17.0 - 2026-12-06

One Satori. Desktop now looks and works like Satori for Android, so moving between the two feels like one app. Text is set in Inter, bundled with Satori, with Source Serif 4 for article titles. Articles read at 16, an opened post at 18, and names at 14. Muted text is darker in light mode, so it's easier to read, and photos and videos have rounder corners. If you chose a font in Settings, Satori keeps it. Pick Default to see the new one.

Every post has a ⋮ menu in its header, shown when you hover over the post, and the same menu opens when you right-click anywhere on it. It holds Copy text, Copy post ID, Copy link and Copy JSON, then Mute thread, then Mute author on other people's posts, or Pin to profile and Delete on yours. It replaces the copy icon. Mute thread hides a whole conversation, whichever post you mute it from, and Satori for Android hides it too. Pinned posts show under a Pinned label at the top of your profile, and other people's pins show on theirs.

The buttons under posts match Android. Repost and Quote share one button, which opens a small menu. The chevron at the end lists who reacted, zapped and reposted, with each reaction and zap amount. The bookmark button is now Add to list: it opens Bookmarks and your bookmark lists, each with a check, including lists you made on Android.

A tick after a name shows that the person's NIP-05 address checks out. Posts made with proof of work can show a "PoW" chip after the time. It's off by default; turn it on in Settings, Appearance.

Replies say who they answer: "Replying to Alice and 2 others" above the text. Click the name for their profile, or the line for the post they replied to. In threads, a rail beside each nested reply shows where it belongs, dashed where a new branch starts. Notifications say "On your post", with that post's words beneath.

Reactions work as on Android. Click the heart to pick a reaction from the same 17 Android offers, or right-click it to like a post straight away. The button shows the reaction you sent, and picking it again takes it back. Before, a click could only like, the other reactions hid behind a right-click, and a reaction couldn't be undone.

Your avatar's menu now holds everything about you: Profile, Bookmarks, Lists, Drafts, Wallet, Relays, Network and Settings, then Sign out. Settings has left the sidebar, and its tabs are now Feed, Posting, Relays, Wallet, Appearance and Data. Satori says "post" and "reposted" everywhere, and its messages are full sentences.

Fixes: the image viewer used only the top half of the window. Pictures now fill it, and a click on the dark area around one closes the viewer. Right-clicking the heart or the zap button no longer opens the post's menu as well.

## 0.16.0 - 2026-12-02

Nothing skipped or cut off. The timeline no longer leaves gaps after a refresh, at startup or after a long scroll. Before, posts between the newest ones and the ones already shown could be left out, and scrolling down never brought them back. A refresh now loads everything down to the posts you were reading. If too many arrived to show at once, the timeline starts again from the newest and fills in as you scroll. Posts published while your computer slept, or while Satori was offline, also load when you refresh. Before, new posts arriving first could make the refresh skip everything in between.

Threads scroll as one page. Before, only the replies scrolled, so a long post or a long chain of earlier posts could be cut off with no way to reach the rest. A reply you open starts at the top of the screen, with the earlier posts above it, and replies or earlier posts that load later no longer move what you are reading. Comments loading under an article no longer send you back to the top.

Long posts no longer take over the timeline. A post longer than about 18 lines shows its first 12, with a Show more button that expands it in place. Photos, videos, link previews and quoted posts still show below it. The post you open in a thread always shows in full.

Videos keep the same size before, during and after playback, so starting one no longer pushes the rest of the post down. Previews show the whole video shape instead of a cropped 16:9 box, and the controls now sit over the bottom of the video.

Each install of Satori now keeps its own sign-in and wallet secrets. Before, the Flatpak, a native install and the AppImage shared them, so signing in or out of one could sign another out, and just opening the login screen could stop a signer from reconnecting. Existing sign-ins keep working after the update. Secrets saved by earlier versions stay in your keyring for installs that haven't updated yet. Once every install has updated, you can remove the old `io.github.Letdown2491.satori` entries that have no install id in your keyring app.

Fixes: clicking an empty text field's placeholder and then typing could crash Satori. A tap on the zap button could be lost, and a zap that failed before paying could stay in progress with no message. The deb now recommends the right GStreamer packages for Debian and Ubuntu, so video and audio play after a normal install.

## 0.15.0 - 2026-11-28

Drafts, rebuilt. Every kind of post can be a draft now: notes, replies,
quotes, photos, videos, polls and articles. Each draft syncs on its own,
encrypted, using NIP-37, so it can also show up in other apps that support
it, such as Dark Wisp. Opening a draft no longer removes it. It stays
until its post is published or scheduled, or you delete it, so undoing a
post keeps it too. Compose starts blank, with a Resume draft line when
there is one to pick up. Your writing is saved on this computer every
couple of seconds, so a crash or a lost connection doesn't cost you your
words, and it syncs when you close the composer. If you edit a draft on
two devices, both versions are kept. A draft from another app that Satori
can't edit without losing part of it opens read-only, with a Copy text
button. If you have private relays set up (kind 10013), drafts sync only
to those. Settings, Relays now shows that list and lets you change it. It
may have been set by another app. If a relay stops drafts from syncing,
the Drafts page names it. Signing out warns you if any drafts haven't synced. Drafts
from earlier versions are imported once. Earlier versions of Satori won't
see drafts made in this one.

This also fixes a way to lose every draft: closing an empty composer
before your synced drafts had loaded, or after your signer failed to
decrypt them, could erase them all.

Browse replaces Articles in the sidebar. Pick Articles, Photos, Videos or
Polls to see just those posts from people you follow, or add any of them
as a column. Photos and Videos show photo and video posts, not notes with
media attached. With columns on, the Browse button is hidden, because the
+ button adds the same pages. Your existing Articles columns still work,
and so does the A shortcut. Home stays as it was. Live updates on Home also no longer
depend on which of your columns loads first. A page with nothing saved yet
now shows that it is loading until your relays answer, instead of saying
"Quiet here" too soon.

Polls remember your vote. A poll you already voted in shows your choice
and the results instead of asking you to vote again, wherever it appears,
and voting on one page updates the others. Votes cast in other apps show
too when they are on your relays or the poll's. Votes now also go to the
relays a poll asks for, and results include the votes there (up to five
relays for each poll). Results now count each person's newest
vote from before the poll closed, and one choice per vote in
single-choice polls.

Security: this release updates the nostr libraries (nostr 0.45.8,
nostr-sdk 0.45.7, nostr-connect 0.45.4). Satori did not check that replies
on your signer's relay really came from your signer (GHSA-p75g-5jp7-w3wj,
rated high). Someone else on that relay could make signing requests fail
and, with a lucky guess, fake a reply. Your private key was never at risk
from this, because Satori never has it. Satori now ignores replies from
anyone else, and checks that each signed event is the one it asked for. A
signer that changes a post before signing it will now get an error.

If Satori hits an internal error, it saves the code location to
`crashes.log` in its data folder on your computer. Nothing is sent
anywhere. Error details that could include private text, such as part of
a note, are left out. This doesn't catch every kind of crash.

Privacy: Satori now signs in only to your own relays: the ones in your
relay list and your private relays. Before, any relay that asked could
learn which account you use, including one chosen by a poll's author, and
your signer could be asked to approve it. Other relays that require
sign-in may no longer load. Satori's data folder can now be read only by
your user account on the computer.

Switching accounts: if your signer was slow, your last account's follows,
mutes, bookmarks, filters or relays could load into the next account, and
some could have been published in its lists. Satori now checks which
account is signed in before it changes any of these.

Much less writing to disk: saving someone's follow list no longer adds
search entries for everyone on it, which Satori never used. In a test on a
copy of a large store, saving 40 lists of 850 people wrote about 39 MB
instead of 851 MB. Cleanup of old data also uses less memory, and long
sessions no longer keep poll and goal data for posts that have scrolled
far out of view.

Safer files: if the file holding your queued or scheduled posts is
damaged, Satori keeps a copy. If it can't be read, Satori won't replace
it. If a scheduled post can't be saved, Satori says so instead of showing
it as scheduled. The compact copy of the store is used only if it holds
exactly the same posts, and posts deleted while it was being made stay
deleted.

Filters: several large patterns could stop all your patterns from
working, and muted hashtags in some alphabets could be missed. Both are
fixed.

Backups: exporting your lists could save an old version of your follows,
mutes, bookmarks or relay list if your relays sent more than one. Satori
now saves the newest version it can find. Backups made in earlier
versions may contain old lists, and restoring one replaces your current
lists, so export a new backup.

Relay list: Satori now looks for a newer relay list before publishing
yours, so it doesn't undo a change you made in another app. If it finds
one, use Reload to see it. A relay with read and write both turned off is
no longer removed without warning, and you can't add the same relay
twice. Relay addresses keep capital letters after the domain, such as in
an access code. Satori no longer disconnects your own relays as idle.

Sign out works again: the first click closed the menu instead of asking
you to confirm.

Smaller fixes: private relays get more time to answer when drafts sync,
and if syncing fails, the log says why without naming the relay. The
composer no longer gets stuck if a post or schedule ends without an
answer. Errors caused by relays or limits no longer say "bunker
connect failed". The app descriptions no longer mention direct messages
or Tor, which Satori doesn't have, or say that videos never download
before you tap: Satori may fetch the start of one for its preview.

## 0.14.0 - 2026-11-27

Spam replies no longer ring the bell. Someone none of your follows follow
now counts as outside your network once enough of your follows' contact
lists are loaded, so a brand new throwaway account replying to you lands
in the hidden list instead of your notifications. Mentions from outside
your network are held the same way, the bell dot no longer lights for
anything the notifications page would hide, and zaps always come through.

A new Filters tab in Settings. Mute words, phrases, hashtags and regular
expressions; matching notes collapse with the reason and a Show button,
in timelines, threads and search, and move to the hidden list in
notifications. Words and hashtags are saved privately in your mute list,
so other clients can use them. Satori also spots disguised spam on its
own: notes that swap in lookalike letters from other alphabets, or the
same message sent by several accounts, from people outside your network.
Muted accounts no longer show up in threads or search results.

Settings tabs are reordered: General, Content, Filters, Trust,
Notifications, Composing, Relays, Wallet. The duplicate-content filter
and its list of caught spammers moved to Filters.

Threads and notifications are tidier. Reply counts skip replies the
thread hides, so a note whose only reply is spam no longer shows a 1.
Hidden and collapsed replies sink to the bottom of the thread. The
notifications page opens with the newest items already in place, and
clicking the bell while you are on it loads what just arrived. Reaction
rows now show which of your notes was reacted to.

Faster, quieter startup. The timeline shows placeholder rows while it
loads instead of "connecting to the relays" in two places, and says
"Still reaching your relays" only if they take more than a few seconds.
With a remote signer, the fresh timeline no longer waits for your
private lists to decrypt. Satori starts connecting to your relays while
the saved timeline is still loading, and the saved timeline itself
loads in a fraction of a second right after a reboot, down from several
seconds. Nothing heavy runs before your timeline appears anymore.

On btrfs (the Fedora default), Satori now keeps its local store out of
copy-on-write, which made the first launch after a reboot very slow. An
existing store is copied once in the background while you use the app,
and the new copy takes over at your next launch.

Store maintenance stays out of your way. The occasional store
compaction now copies in the background during a session and hands
over in about a second at the next launch. Before, a compaction that
couldn't finish in the background rebuilt the whole store before the
window appeared, which could take minutes. The daily cleanup of old
notes also removes them in batches instead of one disk write each.

Avatars and images now stay cached between launches. Until now, every
launch emptied the image cache and downloaded everything again.

Settings, General has a new Text group: pick a font for the whole app,
and a size for notes, replies and articles. Any installed font works.

Smaller fixes: scrolling the gif picker no longer scrolls the timeline
behind the composer, and the Settings tabs are evenly spaced.

## 0.13.0 - 2026-11-27

Gifs animate on hover again: since 0.12.0 every hover preview was being
refused, so the gif tiles stayed still. Two quick taps on different videos
now always play the one you tapped last.

Sturdier on disk. Your session, preferences, zap history and wallet
connection are written atomically, so a crash or power loss mid-save can
no longer sign you out or reset your settings. Older stores are recognized
correctly for future format upgrades.

The window appears immediately at launch, even while your keyring is
still unlocking. Screen readers can now see and press the main controls:
the note actions, the sidebar, the composer and the sign-in doors.

Threads open faster: the replies you already have show at once, and
the rest arrive in two quick rounds instead of four slow ones, without
jumping you back to the top. Replies are also asked for where they are
most likely to be, the original author's own inbox relays. Clicking a
reply now opens that reply, with the posts it answers shown above it as
readable posts, and a link to the full thread. Reply previews and quoted
notes in the timeline read in full-strength text instead of faded grey.

Pictures and videos display whole again. Some pictures had their bottom
cut off in the timeline (tall photos especially, and any post whose size
tag didn't match the picture), and videos with unusual widths played
sheared diagonally with green edges.

Your mute and bookmark lists are safe with other clients. Muting or
bookmarking in Satori used to rewrite entries it didn't understand: muted
words and hashtags from another client came back as broken key entries,
bookmarked articles and links were mangled, and a list carrying relay hints
could be read as empty and overwritten. Every entry now survives untouched,
and a list Satori can't decrypt is never overwritten.

Safer QR sign-in: the nostrconnect library (0.45.3) now rejects a signer
that answers without the connection secret, which could have let a
stranger on the relay pose as your signer.

Under the hood: the renderer moves to gpui-pre 0.3.14 (wgpu 30), the file
picker to rfd 0.18, a crash in one background task can no longer cascade
into the whole app, and profile and engagement lookups no longer build a
text key for every visible note on every frame.

## 0.12.0 - 2026-11-21

Gifs, done properly. The composer has a gif button: type to search, hover
to preview, click to pick. The pick publishes as a real attachment, an
imeta-tagged gif that every client renders, not just this one. In the
feed, gif posts animate when you hover and play with controls when you
click, and a click always plays: even if you crossed three gifs on the
way there, none of them can hold your tap hostage.

Storage you control. Settings gains retention levers: keep notes,
pictures and the rest for a span you choose (a week to ten years), and
the store vacuums what aged out on its own schedule.

Under the hood, the store learned versioning. The on-disk format now
carries a schema stamp and a migration runner, so a future format change
converts the store in place at boot instead of asking for a fresh login,
and a downgrade is refused with a quiet screen before anything opens.

Bunker honesty. When a NIP-46 signer stops answering, an amber pill reads
"Signer unreachable, reads still work" where the outbox pill lives: no
dismiss, no button, gone the moment the signer returns.

Around the house: Settings gains a Content tab for the feed's kind
catalog, sign out moved into the avatar menu, and a fresh start opens
three columns. A relay that failed three writes in a row used to sit out
of the publish fan-out forever; it now comes back on its own within ten
minutes, and when the fan-out does skip a relay, the log says so.

As with every release, a five-lens audit (performance, system usage,
memory, security, duplication) ran over the batch before the tag. Its
densest vein was the gif picker's hover machinery: hover is not intent,
so a preview never opens a browser tab, a sweep across the grid builds
nothing, and a build nobody wants any more is dropped rather than parked
looping. It also caught a store stamp that could desync from the
generation it describes, a self-heal path one rename away from stranding
a recovery, and smaller finds, all fixed.

## 0.11.1 - 2026-11-20

Reading and pictures settle down. Note text now keeps the spacing its
author typed: single line breaks stay tight, and a blank line between
paragraphs actually shows one, instead of everything reading as one
evenly-spaced run. Profiles' about text picks up the same rhythm, and
keeps its paragraph breaks where they used to be dropped. Big pictures
arrive pre-sized for the screen: oversized originals are re-encoded once
on fetch, so a couple of huge photos can no longer push the picture
cache over its memory budget and flash everything on screen blank while
it refetches, in single column, in multicolumn, and worst on the
articles page.

## 0.11.0 - 2026-11-20

Zaps grow up. The zap sheet is a real dialog now: the amount is a big
typeable number (pick a preset pill to seed it, type over it), a message
can ride the zap (256 characters, delivered with the payment), and the
preset strip is yours to shape: save any amount plus message as a pill
from the sheet, remove one with a right-click, or manage the whole strip
in Settings under Wallet. Two new preferences live in the sheet itself:
a zap can be sent anonymously (signed with a throwaway key, so the
receipt carries no name; the receipt publishes through neutral public
relays rather than your own, which would give the anonymity away), and
the quick tap on a note's bolt can be turned off, so tapping opens the
sheet instead of instantly sending. The tap amount is configurable too,
in the same Settings pane.

Profiles can be zapped. A profile's header carries a Zap button between
follow and mute, and the zap lands as a profile-level payment with no
note attached.

Other ways to pay. Some people publish their payment addresses from
other services (Venmo, Bitcoin, Monero and friends) as NIP-A3 payment
targets. Where an author publishes them, Satori shows quiet chips on
their profile and in the zap sheet: one click opens the address in the
service's app or page, right-click copies it. Chips never attach an
amount, and they appear even when no wallet is connected, so the
payment affordance has no dead end.

Zap messages also surface where the zaps do: a notification for a zap
that carried a message shows the message.

As with every release, a five-lens audit (performance, system usage,
memory, security, duplication) ran over the batch before the tag. It
caught two real bugs: profile zaps could never receive their final
confirmation (the receipt check looked for a marker no receipt carries,
so the bolt stayed amber forever after a successful payment), and
anonymous zaps leaked the identifying relay list described above. Both
are fixed, along with smaller finds: a stale receipt can no longer
confirm a new zap, and oversized zap messages can no longer silently
fail a payment.

## 0.10.0 - 2026-11-19

Editing your lists can no longer wipe them. Follow, mute, and bookmark
lists were rebuilt from what the session had in memory when you toggled,
so a change made in the first seconds after launch (before your lists
finished loading), or one made from another client mid-session, could
publish a shorter list over the relay's full one. Every list publish now
starts from the newest copy of the list Satori knows (the local store,
with one fallback fetch when it has none), keeps the parts of the old
event a toggle does not touch (a follow list's relay hints, a mute
list's public entries), and refuses to publish a removal when it has
nothing to remove from. This is the same shape Amethyst ships, proven there by years of daily
use. A second five-lens audit of the whole release then caught three
last holes: an un-bookmark skipped the same protection, an unmute
could silently come back the next time you muted someone else, and
the background store rebuild held too much in memory at once on large
stores. All three are fixed, and a failed store swap can no longer
delete the backup copy it was recovering from.

Your relationships live on one page now. Your profile picture at the top
of the rail opens the me menu, and its new Network row opens a page with
two segments: Following (people you follow) and Muted (people you have
silenced, which until now you could not see anywhere). Every row carries
the actions that fit the relationship: follow or unfollow, mute or
unmute, right there in the list, no more visiting each profile to manage
who you hear from. (An early build also tried a Followers segment: Nostr
has no global followers list, the reverse lookup undersold the real
number by an order of magnitude, and a confidently wrong list is worse
than its absence, so it did not ship.)

The event store keeps itself lean. The store's file only ever grows,
even after notes are deleted or pruned: the space stays allocated until
the store is rebuilt. Satori has shipped an explicit offline rebuild
(the `--vacuum` flag) since 0.5.0; the app now runs the same verified
rebuild automatically when the store has grown half again past its size
at the last rebuild (at least 64 MiB of growth, so small stores never
churn) — and the rebuild runs in the background while you use the app,
never in front of it: the slimmed store swaps in at a later launch, so
no launch waits on the rebuild.

Alpine packages are signed by a persistent key: one keypair signs every
release, on both architectures, so the "UNTRUSTED signature" warning apk
showed on first install is fixed for good. Trust the .pub once and every
future version verifies clean. From this release on:

    wget https://github.com/Letdown2491/satori-desktop/releases/download/v0.10.0/satori-desktop-0.10.0-<ARCH>.pub
    sudo cp satori-desktop-0.10.0-<ARCH>.pub /etc/apk/keys/
    apk add ./satori-desktop-0.10.0-<ARCH>.apk

(If you were sideloading with `--allow-untrusted`, stop needing it.)

Connections come back faster. A full audit of the relay connection
lifecycle surfaced real gaps in how Satori recovers: the reconnect
nudge after sleep was a no-op in exactly the case it existed for (every
relay asleep-disconnected), so recovery rode the SDK's own timers, up
to a minute or more. The nudge now force-retries each dead relay the
moment the machine wakes, short lid-closes included; relays added for
routed reads actually connect now (some followed-author reads could
sit empty for a whole session); the live bell's re-arm no longer has
terminal failure paths; the wire column and engagement counts survive
a relay restarting under them; and a relay that answered brownout
queries with nothing can earn its way back into the read rotation.

## 0.9.2 - 2026-11-16

@mentions inside note bodies now show people's names everywhere, not just
in the notes and articles timelines. A mention in a note is a raw npub
token that the renderer turns into a name by looking the person up; the
page fetches only ever looked up note AUTHORS, so the same note showed
@name in the timeline and @npub1… in the notifications page or on a
profile (it worked sometimes, when another pane happened to have fetched
that person). The page builders now include everyone a body mentions, and
the notifications and profile views patch names in as they land. Fixing
this also un-broke the notifications page's receipt names, whose update
channel was silently dropped.

Notification rows carry the copy-the-event-id seal that notes and
articles already have: it sits on the timestamp and copies the note on
screen (the boosted note for a repost; receipts that show no note get no
seal).

The Library has left the sidebar, and then the Library itself left. Your
profile picture at the top of the rail now opens a small menu: View
profile, Bookmarks, Drafts, and Lists, and each one is its own page with
its own name and back button. One fewer icon in the rail, and your
things live in one obvious place: under you.

Threads stop flashing their images. A thread pinned every picture it
contained against memory pressure, and on photo-heavy threads that pin
silently ran out partway down: the pictures on screen lost their
protection and blinked out and back as you scrolled. Threads now protect
exactly what is on screen, like every other page, and the reply list no
longer re-animates itself when names and context land in the background.

## 0.9.1 - 2026-11-15

The live notification subscriptions survive relay CLOSEDs. A relay that
answers CLOSED for one of the live bell's subscriptions (subscription
pressure, a relay restart, an auth flip) used to lose that subscription for
good: the SDK removes a CLOSED subscription and never re-sends it on
reconnect, so the bell dot and the new-notes pill starved silently for the
rest of the session. The live loop now re-arms both subscriptions when a
relay takes one away (debounced to one re-arm per minute), and the routed
relay trim no longer skips its own job: stale relays are evicted for real
(a silent no-op let the client's relay set grow unbounded), while relays
still hosting subscriptions are re-stamped instead of evicted, so the
trimming can never kill the live bell.

Relays that refuse a query for a reason we can satisfy are no longer
treated as read-denials. purplepag.es (the profile and graph relay)
answered our wider queries with "limit too high: 1000 (max 500)", and
every refusal stamped the relay read-dead for 12 hours, cutting profile
fetches off from the one relay best at them. A limit rejection or a
NIP-42 auth challenge now leaves the relay in the read rotation (the
query simply gets no contribution from it, or the challenge is answered
with the session identity); genuine refusals (paywalls, restrictions,
bans) still stamp the relay read-dead, and refusal log lines now include
the relay's reason text. Our own network queries now cap at 500 events
(the strictest mainstream relay limit), so strict relays answer them
instead of refusing them.

The routed fan-out no longer dials other people's personal firehose
endpoints. A relay list entry like `wss://filter.nostr.wine/<npub>` is a
per-customer subscription: only the key in the path can answer its auth
challenge, so a follow's endpoint was an endless
authenticate-and-fail loop for us. Those entries now screen out of the
routed set (our own, if we ever list one, still works).

Auth flows gained observability: a relay refusing our signed auth event
(unpaid tier, an unwelcome key) now logs as "auth rejected" instead of
vanishing, and a mock auth-gated relay test proves the full
challenge-sign-accept dance delivers (so a challenge line that repeats
forever pins the failure to the signer leg, e.g. a bunker that won't
sign kind 22242).

The notifications page now verifies that each row is actually about you.
The mention query asks relays for notes carrying your key in a p tag, but
the answers were trusted as-is: a relay that mis-serves the filter could
paint strangers' notes as "mentioned you" (the @geek report). Every row
is now checked client-side: your key in a p tag, your key in an
addressed a tag, or a reference to one of your recent notes. Zaps,
reactions, and reposts all clear this check naturally; nothing a relay
injects does. The live bell already verified exactly this and is
unchanged.

## 0.9.0 - 2026-11-15

Video tiles earned their picture. A note's video now previews its first
frame instead of a bare box: the sniff pipeline finally reads the frame it
prerolls, big files answer a ranged head request, and files whose decode
tables live at the file's end (moov-at-end mp4s, every GIF-to-MP4
conversion) ride the same guarded range-proxy inline playback uses to pull
exactly the bytes the decoder asks for. GIF-encoded-as-mp4 clips play
inline now too: the vendored video player accepts the zero-framerate caps
those converters emit and no longer drops every frame that arrives without
a duration. The head-sniff's download cap tightened from 2MB to 1MB (files
that need more fall through to ranged fetching rather than over-fetching
blind).

Every note timestamp gained a copy button: one tap puts a `nostr:nevent1…`
(or `naddr1…` for addressable kinds) URI on the clipboard, with a short
flash to confirm the copy.

Notes with a plain link now show a preview card: the page's og: metadata
(site, title, description, thumbnail) fetched when the note scrolls into
view, capped and parsed defensively, with the thumbnail riding the ordinary
image cache. Strict Tor keeps previews off entirely. Links in note bodies
are cleaned up too: the well-known tracking params (fbclid, gclid, the
utm_* family and friends) are stripped before display, before click-through,
and before any preview fetch, so your clicks don't share their tags with
trackers.

Clicking the "new notes" chip is fast now: the notes the live feed already
saved paint immediately, and the relay round deepens in the background,
while the chip reads "Loading new notes…" until they land. In multicolumn
view the chip appears on the notes timeline only (it used to double up on
the articles column). Feeds start up faster for the same reason: page
landings no longer wait on a metadata round trip for authors the profile
cache has never seen; names and avatars patch in as they resolve. Behind
the scenes, the trust-graph's list fetch fires once per launch instead of
once per pane, and link previews load when a note scrolls into view rather
than for every note the relays push. Preview cards now appear for
extension-less web pages (a wiki slug, an App Store link used to render as
a broken picture tile that suppressed its own card), and flaky preview
fetches give up after five tries instead of retrying forever.

The disappearing-image class is closed for its remaining roots. Preview
thumbnails now come back when memory pressure drops them (they used to go
dark for the whole session once evicted), the notifications pane re-asks
for evicted images as its rows render (it only fetched at arrival before,
so anything evicted never recovered), and the relay wire pane does the
same for its rows.

The multicolumn workspace's add-column button moved from the end of the
column row (where adding a column meant scrolling the row first) into the
sidebar, above Settings. It shows while the workspace is up and the menu
it opens sits beside the rail.

## 0.8.0 - 2026-11-14

The interop pass continues on two fronts: what a note can ask for, and
where a publish goes.

Zaps learned arithmetic. A note with a zap split (NIP-57) now pays every
receiver: weights are relative, an unweighted receiver on a partially
weighted note gets nothing, a receiver with no lightning pointer fails
alone instead of failing the whole split, and a retry replays every
pending record. Zap goals (NIP-75) render as cards with live progress, a
raised-of target line, and a closed marker once the ask's deadline
passes.

Comments learned addresses. A comment on an article, picture, video or
wiki now whispers "on {name}'s note" in the notifications pane and opens
the parent by its coordinate (NIP-22): the thread fetches the
addressable anchor, learns its id, and rides from there; long-form
parents land in the reader.

The feed grew surfaces for the kinds it already carried: content
warnings veil until revealed (NIP-36), emoji shortcodes render their
images (NIP-30), subject lines headline the row (NIP-14/24), and an
unknown kind that carries an alt tag renders that description instead
of vanishing (NIP-31). Picture metadata parsing is pinned against real
client fixtures (NIP-68).

Publishing learned phase 2 of the NIP-65 routing: the app keeps
per-event seen-on memory, deletion checks ask the relays where the
original lived, profiles and relay lists publish to every known relay
so they exist where we only read, personal kinds (mute lists,
bookmarks, drafts) never broadcast, and a foreign inbox relay visits
for one publish and leaves instead of joining the pool forever.

Composing got friendlier. The emoji picker inserts the unicode
character instead of the :shortcode:; the reaction row's heart grows a
right-click quick-set (five positive glyphs plus the heart) with
tooltips; and emoji render in color at last: a vendored gpui patch
exempts the known emoji fonts from the primary-font gate, and the
composer field splits its text runs so emoji clusters ride the color
face.

Mentions learned people. The typeahead matches display name, handle,
NIP-05 and pubkey hex, and finds anyone you interact with, not just
accounts you follow; the profile mirror is seeded from the disk cache
at launch, so names resolve on the first keystroke after a restart.

The screen learned to work in columns. A rail toggle (or the c key)
opens a TweetDeck-style workspace: up to six stream columns pin side
by side, each live, each scrolling on its own; the streams are Home,
Articles, Notifications, Search, any hashtag, an author (pinned from
a profile's + Column button), or a relay (pinned from the + menu,
live only: what that relay pushes while the column is open, no
history). Drilling into a thread, article
or profile still takes the whole width, and Esc hands you back to the
columns exactly as you left them. The layout persists across
restarts: which columns, in what order, how wide. Columns reorder by
dragging their header and resize from their right edge, the rail
keeps out of the way, retiring the button of a stream already pinned,
and h/l hop the focus between columns, scrolling the target into
view. The columns never narrow: the row scrolls horizontally when
they overflow.
Two follow-up fixes from the first days with it: repost rows carry
the boosted note's action bar (the envelope used to render bare), and
the columns' add and remove buttons read at full ink.

The render riders close the interop pass's last open surfaces.
Pictures and videos with a `d` tag now show comment counts on their
action row, and clicking one opens the comment thread by its address
(NIP-22) — the thread was unreachable by id before. Voice notes render
as a row with the author's waveform and duration, and play inline
(NIP-A0): one player at a time, the same guarded door as the video
player, strict Tor degrading to the browser link. Code snippets (NIP-C0)
render in a monospace card with the file's name, language, description
and license, and a tap copies the code. A kind the app has never heard
of now renders as a quiet "unrendered kind N" line instead of
vanishing; nothing arrives invisible.

Under the hood, the interop batch got its five-lens audit (the same
performance / system usage / memory / security / duplication pass as
the previous two cycles) and the findings landed: the feed's
parent-whisper and comment-count maps are capped so a long scrolling
session cannot grow them for the process lifetime; secrets (nsec,
bunker pairing and client keys, the wallet's NWC secret) are wiped from
freed heap; the single-instance socket verifies the connecting peer's
uid and fails closed; the auth-URL door only opens http and https
links; the mention scan was moved off the per-keystroke hot path; and
the wallet pump no longer reads its own entity mid-construction at
startup. The columns batch got its own five-lens pass, and the
findings landed: a closed relay column's socket used to leak (its
pump held the subscription open after the view died; the pump now
exits with the view and the relay task unsubscribes on an idle
check), the wire column snapshots its data like the feed's instead of
deep-copying it per frame, relay URLs pass the same screening
everywhere they are typed, restored or dialed, and five hand-copied
code shapes collapsed into shared kernels, and the render-riders cycle
collapsed the fourteen publish call sites and the two schedule paths
onto shared task kernels. The riders and the refactor got the same
five-lens audit, and its findings landed: a voice row's tap on a
non-https attacker URL no longer hands the link to a desktop handler;
the comment-count fetches batch instead of firing one subscription per
picture (unbounded on the bookmarks pane); a double-tap on a voice row
can no longer spawn two players mid-build; the relay column's quote
embeds and in-flight author ledger are capped so nothing rides outside
its bounds for the session's life; and the guard sequence both players
share, the FIFO trim, and the signed-event test fixture are one kernel
each instead of hand-copies.

## 0.7.1 - 2026-11-13

The attachment-interop fix, hours after 0.7.0: a note's attached image
or video now puts its URL in the event content beside the imeta tag.
NIP-92 lets a client ignore an imeta that matches no content URL, and
the strict ones did: the attachment showed in Satori and nowhere else.
Comments get the same treatment, and an author who pastes the URL
themselves gets no duplicate. Picture and video posts were already
self-contained by design.

## 0.7.0 - 2026-11-13

The interoperability release: NIP-faithful surfaces where the client was
thin, each landed against real published-event fixtures. Comments became
a surface: kind-1111 threads render and compose on articles (the reader
grew a comments section with a reply affordance), comment counts ride
the feed bubble, and the core preserves roots and addressable targets
through nested fetches. Replies reach who they're for: publishes now
additionally target the parent author's and tagged users' inbox relays
(their kind-10002 read sets) and where the parent was recently seen, so
a reply no longer vanishes for an author who shares no relay with us.
The notifications pane gained an accurate tally strip: counts come from
the classified rows themselves, so a chip's number and its tap's row
list agree by construction, scoped by a 24h/7d/30d dropdown that
remembers its choice.

The wallet got paste-time protection (a merged outside contribution):
relays inside nostr+walletconnect:// and bunker:// URIs are screened
before any socket opens, private-address relays ask first, consents
live in the settings pane for revocation, and the wallet client is shut
down properly when a second URI replaces it. Cleartext ws:// relays are
refused outright.

Media discipline: every pane pins exactly what is on screen, so images
stop disappearing while a page idles and RAM stops ballooning on photo
profiles. The pin registry is owner-keyed with a per-owner byte cap, so
no surface can hold the whole photo budget hostage, and closing a pane
releases its pins. The reader caps comment fetches and windows their
avatars. Big pictures load now: the media path's total-request timeout
is gone in favor of connect and idle-read bounds. The flatpak now
carries the PulseAudio permission, so inline video plays its sound (the
audio socket was masked, so inline video played silently).

Under the hood: the pre-release five-lens audit (performance, system
usage, memory, security, duplication) fixed its verified findings, the
consent ledger is written atomically with 0600 permissions, preferences
sync defers to newer local edits (feed settings no longer revert at
login), the engagement engine lives in one implementation, and clicking
a user in a thread opens their profile.

## 0.6.0 - 2026-11-12

The replies-and-repairs release. Replies became surfaces, not a page: the
composer sheet opens from any action row, thread included (the full form
with attachments, alt text, preview and schedule in a card over the
current pane, replying-to line and post snippet on top), and the zap
sheet became a proper overlay with its own card. Notifications wear
their glyph anatomy: a reaction leads with its emoji, and reposts and
quotes join the pane. Follow and Mute sit grouped on the profile, and
the undo toast tells the truth past its deadline.

Signing got its biggest reliability pass yet: the first sign after login
works against strict signers (the session wears the handshake-completed
client), the first sign after a restart carries the pairing secret the
URI issued, and signing out and back in no longer strands the app on
the login doors (the shell swap now has its listener attached to every
login screen, not just the startup one).

Under the hood: net_guard is the one IP authority (M5 WP1, decision
D57). The pre-release four-lens audit (performance, resources, memory,
security) fixed ten verified findings: zap receipts no longer run a
signature verification per visible row per frame, repost payloads are
parsed once and shared, a closed pane leaves no resident pump tasks
behind, abandoned signer transports are shut down instead of dropped,
the upload client and the video player respect the IP authority,
signer responses log method names only (the log file is now 0600), the
single-instance socket read is capped, and the shell's navigation
dispatch lives in one place. A flaky web-of-trust test stopped wiping
shared state mid-assert.

## 0.5.0 - 2026-11-11

An iteration release with no theme: the composer grew a Video tab (a
deliberate video post is its own NIP-71 event, instant or scheduled,
videos only), thread notes now carry the full action row the timeline has
(reactions, repost, quote, reply, delete, zap), and the gallery carousel's
arrows and position dots page the gallery instead of opening the thread.

Under the hood: paste-time screening refuses wallet and bunker URIs whose
relays point at private addresses, the publish path refuses expired events
and records its own deletions as tombstones at the door, and dependencies
are current (cargo audit reports zero vulnerabilities). A CI workflow now
gates every pull request, with a cargo-deny pass beside the audit.

New in the final cut: a store vacuum (satori-desktop --vacuum rebuilds the
LMDB store offline, recovering the space deletions left behind) and an
Alpine package beside the deb, rpm and flatpak - the first musl build.

## 0.4.0 - 2026-11-08

The media and long-form release: attachments publish right (a note with an
image is a kind-1 note with imeta; replies keep their thread), the Photo
tab returns as its own picture-post surface, a full article composer
(title, summary, cover upload, topics, markdown body) with strikethrough,
task lists and tables in the reader, and hardenened media fetching
(DNS-rebinding-safe resolution, search only asks search-capable relays).

The composer grew a polish pass of its own: previews on every tab (the
article flips to the reader-faithful view, the rest show the draft as its
feed card), session drafts for every post type with a two-step escape (the
first escape saves and stays), a real editor (word motion, word deletion,
line-wise home and end, a body that scrolls), fields that wrap and grow
instead of clipping, video attachments in notes, a live reading time on
the article, the type selector as a segmented control, and one filled
action bar where Publish is unmistakable. A tag bug that kept satori's own
polls from rendering as ballots is fixed.

## 0.3.0 - 2026-11-07

The trust release: web of trust (in your network / outside, always
annotated, never hidden), a duplicate-content spam filter with receipts,
an auditable notification tier, and the four-lens audit fixes.

## 0.2.0 - 2026-11-07

The polish release: live feed engagement, the relay hint model, scheduled
posts, a full visual pass, and the quick wins (keyboard nav, emoji
typeahead, multi-image carousel, alt text, relay health pane).

## 0.1.0 - 2026-11-02

The first release: the whole client, from the follows timeline to inline
video and zaps.
