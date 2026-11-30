# agents.md

notes for assistants working on this repo.

## what this is

a discord desktop client in rust, ui in [gpui](https://gpui.rs), network in
`src/discord`. it logs in with a **user token**, which breaks discord's tos. don't
add anything that turns this into a bot client or that hides the warning in the readme.

## build

system deps (debian/ubuntu):

```sh
sudo apt install build-essential pkg-config libssl-dev libxkbcommon-dev \
  libwayland-dev libx11-dev libxcb1-dev libxkbcommon-x11-dev \
  libfontconfig1-dev libvulkan-dev
cargo build --release
```

- `gpui` is a normal crates.io dep (`0.2`), not a git dep.
- `[patch.crates-io]` vendors a one-line `xattr` fix (current `libc` dropped `ENOATTR`
  on linux). don't delete it.
- the models and the content formatter have unit tests. a change counts as verified when
  `cargo build --release` and `cargo test --lib --bins` pass and the headless smoke test
  still works:

```sh
DISCORD_TOKEN='...' cargo run --bin headless -- 15
DISCORD_TOKEN='...' cargo run --bin headless -- 20 --send 'hello'
```

- the ui needs a working vulkan driver; llvmpipe is fine on a headless box.
- windows can't be cross-compiled from linux (gpui wants the msvc toolchain). ci does it.

## layout

```
src/main.rs             the whole ui: login screen, rail, channel list, messages, composer
src/format.rs           discord markdown (and mentions/links) -> text + style ranges for gpui
src/store.rs            bounded on-disk cache of channel history + unread counts
src/discord/api.rs      rest client
src/discord/gateway.rs  websocket gateway, reconnects forever with backoff
src/discord/model.rs    serde models + display helpers (display_name, initials, ...)
src/discord/mod.rs      worker thread, Command/Event enums
src/bin/headless.rs     cli smoke test, no window
vendor/xattr            the crates.io patch
dist/                   checked-in linux binary + SHA256SUMS
```

## the worker

`discord::spawn_worker(token, command_rx, event_tx)` starts one thread that owns a
tokio runtime, the rest client and the gateway task. ui code only talks to it through
`Command` and `Event` over `async_channel`.

- one worker per **login attempt**. `Rustcord::begin_login` builds fresh channels and
  replaces `self.commands`; dropping the old sender makes the old worker exit.
- `Rustcord::session` is bumped on every login and sign out. event listener tasks
  compare it and drop events from a worker that was already replaced. keep that if you
  add more paths that start or stop a login.
- `Event::LoginFailed` is only for a rejected token: the ui stays on the login screen
  and shows the error. `Event::Error` is for everything else and renders the error page.
- new `Event` variants must be handled in `Rustcord::handle_event`. `headless.rs` has a
  catch-all arm, but add a useful print there if the event matters for smoke tests.
- the gateway tracks `session_id` + sequence and sends `RESUME` on reconnect, so a dropped
  socket replays missed dispatches instead of re-identifying. an `INVALID_SESSION` with
  `false` drops the session and a fresh identify follows.
- message state lives in the ui (`Rustcord::messages`, a per-channel cache), not in the
  worker. `src/store.rs` mirrors it to `~/.cache/rustcord/cache.json` (50 channels x 100
  messages), throttled and flushed by a 10s timer. `Rustcord::fresh` tracks what was
  fetched this session so a disk-cached channel still refreshes once on open. the cache
  never holds the token. dispatch handlers patch that cache: create/update replace by id, deletes retain,
  reaction events patch counts. keep the cache authoritative instead of refetching a
  channel on every event.
- a command that has nothing to report (typing, reactions) returns `Ok(None)` from
  `handle_command` and sends no event.
- active threads arrive in `GUILD_CREATE.threads` (not from `/guilds/{id}/channels`) and
  via `THREAD_CREATE/UPDATE/DELETE`. they live in `Rustcord::threads` keyed by guild and
  render under their `parent_id` channel; `current_channel` has to check that map too.
- roles (`GUILD_CREATE.roles`), folders (`/users/@me/settings`), forum posts
  (`/channels/{id}/threads`) and rate-limit buckets all feed small maps on `Rustcord`.
  forums are read-only; posting a new forum post is not implemented.
- uploads read a local path typed into the composer (`attach`) or files dropped on the
  composer (`on_drop::<ExternalPaths>`), there is no file dialog. the multipart call is in
  `api::upload_file`. forum posts are created from the composer too.
- `api.rs` tracks `X-RateLimit-*` per `METHOD path` bucket and a global pause; when adding
  a new request helper, go through `request`/`send` so it inherits that. bucket keys come
  from `Api::route_key`, which folds snowflakes to `:id` so every send in a channel shares
  one bucket. per-id buckets silently disable the limiter. a 429 sleeps the full
  `retry_after`; do not clamp it short.
- voice is **state only**: `GUILD_CREATE` carries the initial `voice_states` roster and
  `VOICE_STATE_UPDATE` patches it, which the ui keeps in `Rustcord::voice` and renders
  under voice channel rows. there is no rtp/webrtc code and there shouldn't be without a
  machine that can actually play audio to test on.

## ui notes

- gpui has no text input widget here. both inputs are hand-rolled on `on_key_down` plus
  `read_from_clipboard`: typing, backspace, `ctrl`/`cmd+v` paste, `enter` submits.
  `on_login_key` (token) and `on_composer_key` (message) are near-duplicates, so change
  both when touching input behavior.
- the login field and the composer share `input_focus`, so keys still go to the right
  place immediately after a successful login. don't give them separate handles.
- colors are the consts at the top of `main.rs`; text is `{}` interpolation into `div`
  children, no widget layer.
- messages scroll to bottom through `ScrollHandle` on new/sent messages.
- clicking a message selects it and the action bar above the composer offers reply /
  edit / delete (own messages) / react. escape clears all three.
- rich content goes through `format::render` and is drawn as `StyledText` with
  `with_default_highlights`, so the parent div's text size still applies.
- typing indicators are stored with an `Instant` and filtered against `TYPING_TIMEOUT`;
  outgoing typing is throttled by `TYPING_THROTTLE`.
- messages that contain custom emoji are rendered token by token
  (`render_rich_content`) so images can sit inline; every other message stays a single
  `StyledText`, which wraps better. don't switch everything to tokens, code spans look
  worse that way.
- the attach flow has an in-app directory browser (`FileBrowser`) because gpui has no
  file dialog; drag-and-drop goes through `on_drop::<ExternalPaths>`.
- images are plain `img("https://...")` elements. gpui needs a global http client for
  those, so `main` installs `ReqwestHttpClient` (in `main.rs`) via `set_http_client`.
  without it every image silently fails.
- the member panel is fed by `GuildMembers` (from `GUILD_CREATE`), `PresenceUpdated`,
  `MemberAdded/Updated/Removed`. rosters are capped at 500 members per guild.
- `Rustcord::ack_current` POSTs a read ack (throttled to one per channel per 5s) so other
  discord clients clear their badges.
- the composer keeps a byte cursor (`Rustcord::cursor`); when editing it insert at the
  cursor, never at the end of the string.
- the friends page has an add-friend field (`friend_input` + `on_friend_key`) that sends
  `Command::SendFriendRequest`. it accepts a user id or `username#discriminator`; the
  api picks the endpoint.

## client fingerprint

`src/discord/client_props.rs` owns the identity sent to discord: user agent,
`browser_version`, build number and the `X-Super-Properties` json. both the gateway
`IDENTIFY` and the rest header are built from it, because a mismatch between them marks
the session as a patched client, which is the fastest way to get an account flagged.

- never hardcode a version in one place and not the other; `browser_version()` and
  `user_agent()` are both derived from `CHROME_MAJOR`.
- `encoded()` is hand-rolled base64 so we don't pull a crate in for it. there are
  reference-vector tests.

## testing without an account

`api.rs` reads `RUSTCORD_API_BASE` so the client can be pointed at a local stub. the tests
in `api.rs` spin a `TcpListener` and assert the fingerprint headers and that a 429 waits
out `retry_after`. extend those instead of testing against live discord.

## tokens

read in this order: `$DISCORD_TOKEN`, the token file
(`$XDG_CONFIG_HOME/rustcord/token`, `~/.config/rustcord/token`, `%APPDATA%\rustcord\token`),
then the login screen. pasted tokens stay in memory only.

never write a token to disk, log it, put it in an error message, or commit one.

## releases

- pushing a `v*` tag makes `.github/workflows/build.yml` build windows/linux/macos and
  attach the binaries to a github release. the version in `Cargo.toml` should match.
- `dist/rustcord-linux-x86_64` is a checked-in stripped linux build for people who don't
  want to compile. after rebuilding it, refresh the checksum:

```sh
strip dist/rustcord-linux-x86_64
sha256sum dist/rustcord-linux-x86_64 > dist/SHA256SUMS
```

## style

- lowercase, terse comments that explain why, not what.
- rustfmt is not enforced and the tree is not formatted clean. match the surrounding
  code, don't reformat files you're not otherwise changing.
- conventional commit messages (`feat:`, `fix:`, `chore:`). keep the diff small.
