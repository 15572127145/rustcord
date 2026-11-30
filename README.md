# rustcord

A discord desktop client written in rust with [gpui](https://gpui.rs) (zed's gpu-accelerated ui framework).

yes this is slop, no i don't care

## what works

- logs in with a **user token**: typed or pasted into the login screen after launch, or
  picked up from `$DISCORD_TOKEN` / the token file on startup
- sign out and paste a different token without restarting
- server rail with your guilds plus a `DM` button
- channel list grouped by category (voice and thread channels are listed but not openable),
  dm/group-dm list for dms, unread badges
- message history per channel with "load older", cached per channel, live updates over the
  discord gateway (create/update/delete, typing, reactions)
- markdown-ish rendering: bold/italic/strike/spoilers, inline and fenced code, quotes,
  links, mentions, plus embeds and attachment listings
- date dividers, author grouping, replies, edited markers, reaction chips
- click a message for reply / edit / delete / react; type with a live typing indicator
- member list for the selected server with presence dots (online/idle/dnd/offline)
- friends page with incoming/outgoing requests (accept/ignore/cancel) and one-click dms
- message search: per-server from a channel header, per-channel in dms
- active threads are listed under their parent channel and open like any channel
- forum channels list their posts; typing in a forum creates a new post (title = your text)
- guild folders from your discord settings, collapse by clicking the folder tile
- role colors in the member list and on message authors
- emoji picker above the composer (reacts when a message is selected); custom emoji
  render from the cdn, inline in messages and in reaction chips
- `browse` opens an in-app file picker for uploads (there is no native dialog in gpui)
- uploads: `attach` takes a file path, or drag files onto the composer (no native file
  dialog in this ui)
- in-app toast for messages that land in another channel, click to jump
- rate-limit headers (`X-RateLimit-*`) are tracked per route and global limits are respected
- recent messages and unread counts are cached on disk, so channels open instantly after
  a restart (bounded to 50 channels x 100 messages, never includes the token)
- avatars, guild icons, attached images and embed images are fetched and rendered
- voice channels show who is connected and whether they are muted (no audio, this is not
  a voice client)
- read state is pushed to discord when you open a channel, so badges clear elsewhere
- the composer supports a cursor: arrows/home/end, backspace/delete, shift+enter for a
  new line

## warning

This uses a **user token**, which is against discord's terms of service and can get the
account banned. Bots are the sanctioned path, but they can't see friends, dm lists, etc.
Use at your own risk.

The token is never stored in the repo. On startup it is read from:

1. `$DISCORD_TOKEN`
2. a token file: `$XDG_CONFIG_HOME/rustcord/token` (or `~/.config/rustcord/token`) on
   linux/macos, `%APPDATA%\rustcord\token` on windows
3. otherwise (or if the one found is rejected) the app opens a login screen where you
   paste the token with `ctrl+v` / `cmd+v` and hit enter or `login`

Tokens pasted into the login screen are only kept in memory, they are not written to the
token file. `sign out` in the bottom left goes back to the login screen.

## prebuilt binary

`dist/rustcord-linux-x86_64` is a stripped release build for linux x86_64 (glibc).
It is not static, it needs these shared libs at runtime:

```sh
libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb.so.1 libXau.so.6 libXdmcp.so.6
```

plus a working vulkan driver (gpui renders through vulkan; llvmpipe/mesa works).

```sh
chmod +x rustcord-linux-x86_64
DISCORD_TOKEN='...' ./rustcord-linux-x86_64
```

checksums are in `dist/SHA256SUMS`. There is no windows build; gpui's windows
backend needs the msvc toolchain and can't be cross-compiled from here.

## build

gpui is not on crates.io and links against system graphics libraries. On debian:

```sh
sudo apt install build-essential pkg-config libssl-dev libxkbcommon-dev \
  libwayland-dev libx11-dev libxcb1-dev libxkbcommon-x11-dev \
  libfontconfig1-dev libvulkan-dev
```

then:

```sh
cargo build --release
```

There is a `[patch.crates-io]` entry that vendors a one-line fix for `xattr`, which no
longer compiles against current `libc` (`ENOATTR` was removed on linux).

## run

```sh
cargo run --release
```

then paste a token into the login screen, or export `DISCORD_TOKEN` / write the token to
the config path above to skip it.

```sh
export DISCORD_TOKEN='...'
cargo run --release
```

## headless smoke test

No window needed, useful for checking auth/gateway/rest:

```sh
DISCORD_TOKEN='...' cargo run --bin headless -- 15
DISCORD_TOKEN='...' cargo run --bin headless -- 20 --send 'hello from rustcord'
```

## layout

```
src/discord/api.rs      rest client (users, guilds, channels, messages, send)
src/discord/gateway.rs  websocket gateway: identify, heartbeat, dispatch events
src/discord/model.rs    serde models for users, guilds, channels, messages
src/discord/mod.rs      background worker thread + command/event channels
src/main.rs             gpui ui
src/bin/headless.rs     cli smoke test
```
