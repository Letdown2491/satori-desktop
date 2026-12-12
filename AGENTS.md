# AGENTS.md

Satori is a native Linux desktop app in Rust. The UI toolkit is GPUI (decision
D13); the old GTK4/libadwaita app and the original TypeScript web app are both
retired; their code lives in git history only (the TS reference's final state
is commit `a4b09e8`: `git show a4b09e8:src/<file>`). The build spec is
`DESIGN.md`: read it before working in `crates/`.

## Layout

- `crates/core`: Nostr domain layer (relay routing, signing, storage, NIPs).
  **No UI dependency.** Each module's doc comment names the TS file(s) it ported.
- `crates/app-gpui`: the GPUI binary (`satori-desktop`; package `satori-gpui`):
  the app (the P4 cutover pulled forward: `crates/app`, the old GTK binary,
  was deleted; its `TODO(port)` citations now point into git history). Tokens in
  `theme.rs`, stroke-drawn glyphs in `icons.rs`, views in `views/`.
- `vendor/gpui-pre-wgpu`: the gpui-pre-wgpu snapshot (=0.3.14) with one
  guard clause: known emoji fonts are exempt from the primary-font 'm'
  gate, so color emoji can load as a run's primary face (D66); wired via
  `[patch.crates-io]` in the root `Cargo.toml`. Re-port the clause when
  bumping gpui-pre (all gpui-pre crates move together, `=`-pinned).
- `vendor/gpui-video-player`: 0.1.3 with the zero-framerate fixes (D72),
  the per-frame NV12 stride repack (`Frame::tight_nv12`; padded rows sheared)
  and its gpui-pre pin moved in lockstep with the workspace's; same
  `[patch.crates-io]`.
- `vendor/nostr-lmdb`: 0.45.3 with three patches: the LMDB env opens with
  `NO_READ_AHEAD` (D118; readahead made cold feed queries seconds slow),
  the background copy's hooks (D121, D130: compacting copy, a write log in
  `NostrLmdb`'s save/delete/wipe, and `finish_copy_of`), and no tag index
  for follow lists (D130: `new_index`; a tag filter on kind 3 finds
  nothing in the store). Same `[patch.crates-io]`; re-port all three when
  bumping nostr-lmdb.
- `packaging/`: `install-local.sh` ships the release (bin + wrapper + desktop
  file + hicolor icons into `~/.local`). `self/` +
  `.github/workflows/release.yml`: tag-driven deb/rpm/flatpak builds and
  the Orchard publish (D31). `build-appimage.sh` packs the release binary
  as an x86_64 AppImage inside `ubuntu:24.04`, and
  `build-appimage-sources.sh` collects the bundled libraries' sources by
  hand; the release doesn't attach them (D137). Release notes are written in `CHANGELOG.md`
  first; at tagging, the new version's paragraph is copied into the
  metainfo `<releases>` block.

## Dev environment (the bootc host has no GTK/Vulkan dev headers)

```
podman build -t satori-dev -f Containerfile.dev
podman run --rm -v satori-cargo:/usr/local/cargo:z -v "$PWD:/srv:z" -w /srv satori-dev cargo check --workspace
podman run --rm -v satori-cargo:/usr/local/cargo:z -v "$PWD:/srv:z" -w /srv satori-dev cargo clippy --workspace
```

(The cargo cache lives in the `satori-cargo` volume, so builds stay warm across
container runs. Mount both with `:z`, the shared label, never `:Z`: `:Z` gives
the files to the newest container alone, and satori-web's containers mount this
repo and the volume too, so each locks the others out mid-run with "Permission
denied". If a release run ever leaves the volume root-owned:
`podman run --rm --user 0:0 -v satori-cargo:/mnt:z alpine chown -R 1000:1000 /mnt`.)

Launching on the host: the bootc host lacks `libxkbcommon-x11` (GTK's Wayland
backend never needed it). A copy lives at `~/.local/lib/libxkbcommon-x11.so.0`;
launch with `LD_LIBRARY_PATH=~/.local/lib ./target/debug/satori-desktop`.
Daily-driver install (release): `cargo build --release` in the container, then
`./packaging/install-local.sh` (bin + wrapper + desktop file + hicolor icons
into `~/.local`; `target/debug` can be deleted after).

User-testing loop (local flatpak): release binaries MUST be built in an
`ubuntu:24.04` container, not satori-dev (Fedora 44's glibc 2.43 binaries die
in the freedesktop 25.08 runtime; the runner contract is the same, see
`self/assemble.sh`'s header). Then:

```
./self/assemble.sh
flatpak build-export repo self/tree stable
flatpak build-bundle repo bundles/satori-<ver>-x86_64.flatpak io.github.Letdown2491.satori stable
flatpak install --user -y --reinstall ./bundles/satori-<ver>-x86_64.flatpak
flatpak run io.github.Letdown2491.satori
```

## Gates

- `cargo fmt --check` clean before any push (the PR CI enforces it).
- `cargo check --workspace` clean before any commit.
- Before asking anyone to test UI behavior: **`cargo build -p satori-gpui`**:
  clippy/test do NOT produce the binary; a stale binary has caused a phantom
  "fixed but still broken" round-trip before.

## Conventions

- Rust edition 2024, workspace deps in the root `Cargo.toml`.
- No em dashes in user-facing text (UI copy, metainfo, desktop entries) or
  documents: rephrase with commas, periods, or middots (`·`). Code comments
  may use them, but prefer not to.
- Ported semantics cite their origin (`// TODO(port): <ts-file> — <milestone>`);
  the cited files live in git history (`git show a4b09e8:<path>`).
- Decisions live in `DESIGN.md` §8 (decision log); add, don't bypass.
