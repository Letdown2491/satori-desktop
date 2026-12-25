# Satori

A quiet Nostr client for the Linux desktop: native Rust on GPUI (the
Zed toolkit), one window, a minimalist ink-and-paper visual style.

Satori is built on three commitments:

- **Your keys stay yours.** The app never sees your master private key:
  you sign in through a remote signer (`bunker://` or `nostrconnect://`,
  NIP-46) and every incoming event is verified locally; relays are
  treated as untrusted. No telemetry: crash reports are saved only on
  your computer, without your notes or messages. Satori does not use
  Tor, so it connects directly to relays and media servers.
- **The event stream is the state.** What you read is built from signed
  Nostr events, kept in a local store so your saved timeline opens
  without waiting for relays. Your profile, follows, mutes, bookmarks and
  relay list are Nostr events too, so they work in other apps.
- **Quiet by default.** Notes, replies, comments, reposts, photos, videos,
  polls and articles wait in a short undo window before they are sent,
  and a restart doesn't lose them. You can change its length or turn it
  off. Likes, votes, RSVPs, follows and list changes are sent right away.
  There are no like or repost counters on posts, and the design is
  restrained: whitespace over boxes, one accent color used sparingly.

## Screenshots

![The home timeline, single column](docs/screenshots/satori-timeline.png)

![Multi-column layout: Home, Articles and Notifications side by side](docs/screenshots/satori-multicolumn.png)

## Install

Download a package from the
[latest release](https://github.com/Letdown2491/satori-desktop/releases/latest):

| Package | x86_64 | ARM (aarch64) |
|---|---|---|
| Flatpak | yes | yes |
| apk (Alpine, postmarketOS) | yes | yes |
| deb (Debian, Ubuntu) | yes | no |
| rpm (Fedora) | yes | no |
| AppImage | yes | no |

To install the Flatpak, use the name of the file you downloaded:

    flatpak install --user ./satori-<version>-linux-x86_64.flatpak

The AppImage needs glibc 2.39 or newer (Ubuntu 24.04, Debian 13, current
Fedora) and your system's Vulkan drivers. Make it executable, then run it:

    chmod +x ./satori-<version>-linux-x86_64.AppImage
    ./satori-<version>-linux-x86_64.AppImage

It doesn't add a menu entry or open `nostr:` links by itself.

Each release also includes the public keys for its apk packages. The
Flatpak is published to [Orchard](https://github.com/Letdown2491/orchard)
too. You need a NIP-46 remote signer to sign in. Satori can't create an
account yet.

## Features

Satori is in active development. [CHANGELOG.md](CHANGELOG.md) lists what
changed in each release, including the next one.

- **Timeline:** endless scrolling through your history, with media,
  quotes, reposts (NIP-18) and hashtag timelines. New posts load above
  what you're reading, and a pill counts them. Links get preview cards, and
  common tracking parameters are removed from them.
- **Sources and types:** choose where your feed comes from (the people you follow, a hashtag or a relay) and what it shows: everything, or only notes, articles (NIP-23), photos (NIP-68), videos (NIP-71) or polls (NIP-88). Photos and videos are photo and video posts, not notes with media attached.
- **Columns:** feeds, Notifications, Search or a person, side by side. Each feed column has its own source and type.
- **More kinds of posts:** cards for podcasts, voice messages, code
  snippets, classifieds, git repositories, wiki pages, calendar events,
  highlights and zap goals.
- **Threads:** whole conversations, with NIP-10 replies and NIP-22 comments drawn the same way under notes, articles and other posts. Deep branches fold, opening a reply shows the posts it answers above it, and a box at the bottom answers the post you opened.
- **Composer:** notes, photos, videos, polls and articles, with Blossom
  uploads, a gif picker, @-mentions, quotes and scheduled posts.
- **Drafts:** every kind of post can be a draft. Drafts are saved on your
  computer as you write, and synced encrypted with NIP-37, so they can
  show up in other apps that support it. If you have private relays set
  up, drafts are synced only to those, and you can change them in
  Settings.
- **Polls:** Satori shows the vote you already cast, including votes it
  finds from other apps. It also uses the relays a poll asks for.
- **Zaps:** zap posts and profiles over Lightning (NIP-57, from a wallet connected with NIP-47) or in Scruple eCash, with a message or anonymously. If someone lists other ways to pay them (NIP-A3), the zap window shows those too.
- **Scruple wallet:** create a wallet or import its 24 words, get zapped while you're offline, and send or receive XSL. It's experimental, and a mint holds the money, so keep only what you can afford to lose.
- **Notifications:** replies, mentions, quotes, reposts, comments, zaps
  and poll votes, with reactions optional. Totals cover 24 hours, 7 days
  or 30 days. Anything held back is in a hidden list that says why.
- **Filters and spam:** mute people, words, phrases, hashtags or regular
  expressions. Muted words and hashtags are saved privately in your mute
  list. Satori also uses who your follows follow to hold back likely spam,
  and spots lookalike letters and copied messages.
- **Profiles:** NIP-05 checks, photo and video strips, and npub and
  Lightning addresses you can click to copy. The Network page lists who
  you follow and mute, and the Lists page shows your named lists
  (read-only).
- **Pictures:** shown in their real shape, never cropped, with very tall ones shortened in feeds. Click one for a full-window view that loads a sharper copy on big screens. Right-click any picture or video to save it. Pictures on a dead Blossom server are found on the poster's other servers (NIP-B7).
- **Video:** plays inside the app when you click, one at a time, with controls over the video for the time, skipping, sound, full screen and saving. Space, m and f work from the keyboard. Satori may fetch the start of a video for its preview. Gif posts play when you hover over them.
- **Relays:** choose your read and write relays (NIP-65). Satori finds
  other people's posts through their relays, and signs in (NIP-42) only
  to the relays in your list and your private relays.
- **Local storage:** choose how long posts are kept. Satori cleans up and
  compacts its store.
- **Everything else:** search (NIP-50), bookmarks, list export and import,
  encrypted preference sync (NIP-78), light and dark themes, a choice of
  fonts and text sizes, and support for reduced motion.

### Keyboard shortcuts

These work when you aren't typing in a text box, except Ctrl+Enter.

| Key | Action |
|---|---|
| `n` | Write a new post |
| `j` / `k` | Next or previous post |
| `Home` | Back to the top of the page |
| `e` | Open the first folded replies on screen |
| `c` | Turn columns on or off |
| `h` / `l` | Previous or next column |
| `/` | Search |
| `u` | Notifications |
| `a` | Show only articles in the open feed |
| `s` | Settings |
| `Ctrl+Enter` | Publish, in the composer |

### Not included

Satori does not have direct messages, Tor support, support for several
accounts at once, or requests to erase an account (NIP-62). None of these
are planned for 1.0. Account setup for new users and people search are
planned for a later release, along with more accessibility work.

## Development

On hosts without the GTK and Vulkan development headers, such as bootc or
Silverblue, checks and tests run in a container. The cargo cache lives in
a named volume, so later runs are faster:

    podman build -t satori-dev -f Containerfile.dev
    podman run --rm -v satori-cargo:/usr/local/cargo:z -v "$PWD:/srv:z" -w /srv satori-dev cargo check --workspace
    podman run --rm -v satori-cargo:/usr/local/cargo:z -v "$PWD:/srv:z" -w /srv satori-dev cargo clippy --workspace --all-targets -- -D warnings
    podman run --rm -v satori-cargo:/usr/local/cargo:z -v "$PWD:/srv:z" -w /srv satori-dev cargo test --workspace

Keep `:z` on both mounts, so SELinux lets every container share them. Run
`cargo fmt --check` before you push: the PR checks require it.

To try your changes, build a local Flatpak. Build its release binary in an
`ubuntu:24.04` container, because one built in `satori-dev` won't start in
the Flatpak runtime. [AGENTS.md](AGENTS.md) has the steps. Pushing a
release tag runs the same checks, then builds and publishes the packages
(`.github/workflows/release.yml`).

Layout: `crates/core` is the Nostr domain layer (no UI dependency);
`crates/app-gpui` is the app, and `vendor/` holds the patched libraries.
[DESIGN.md](DESIGN.md) is the design spec and decision log, and
[AGENTS.md](AGENTS.md) covers conventions and required checks. The original TypeScript web app was retired when the Rust port
reached feature parity; its final state lives in git history at commit
`a4b09e8` (`git show a4b09e8:src/<file>`).

## License

[MIT](LICENSE) © 2026 Letdown2491
