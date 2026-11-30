// no console window behind the ui on windows
#![cfg_attr(windows, windows_subsystem = "windows")]

mod format;
mod store;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use std::path::PathBuf;
use std::sync::Arc;

use async_channel::Sender;
use format::Names;
use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use futures_util::io::AsyncReadExt as _;
use gpui::http_client::http::HeaderValue;
use gpui::http_client::{AsyncBody, HttpClient, Request, Response, Url};
use gpui::{
    AnyElement, App, Application, Bounds, Context, FocusHandle, FontWeight, HighlightStyle,
    KeyDownEvent, MouseButton, Render, ScrollHandle, SharedString, StyledText, Window,
    ExternalPaths, TextStyle, WindowBounds, WindowOptions, div, img, prelude::*, px, rgb,
    size,
};
use rustcord::discord::{
    self, Command, Event, model::Channel, model::ChannelKind, model::Embed, model::Guild,
    model::GuildFolder, model::Message, model::Relationship, model::Role, model::User,
};

const BG_MAIN: u32 = 0x313338;
const BG_SIDEBAR: u32 = 0x2b2d31;
const BG_RAIL: u32 = 0x1e1f22;
const BG_INPUT: u32 = 0x383a40;
const BG_HOVER: u32 = 0x3f4147;
const BG_EMBED: u32 = 0x2b2d31;
const ACCENT: u32 = 0x5865f2;
const TEXT: u32 = 0xdbdee1;
const MUTED: u32 = 0x949ba4;
const DANGER: u32 = 0xf23f43;
const LINK: u32 = 0x00a8fc;

const AUTHOR_COLORS: [u32; 8] = [
    0xf23f43, 0xf0b232, 0x23a55a, 0x00a8fc, 0x5865f2, 0xeb459e, 0x9b59b6, 0xe67e22,
];

const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const TYPING_TIMEOUT: Duration = Duration::from_secs(8);
const TYPING_THROTTLE: Duration = Duration::from_secs(8);
const HISTORY_PAGE: u32 = 50;

fn author_color(id: &str) -> u32 {
    let hash = id
        .bytes()
        .fold(0u32, |acc, byte| acc.wrapping_mul(31).wrapping_add(byte as u32));
    AUTHOR_COLORS[hash as usize % AUTHOR_COLORS.len()]
}

/// gpui resolves `img("https://...")` through a global http client. the app
/// doesn't ship one, so back it with the reqwest client we already pull in.
struct ReqwestHttpClient {
    http: reqwest::Client,
    user_agent: HeaderValue,
    /// gpui polls its loader on its own executor, and reqwest needs a tokio
    /// reactor, so requests are handed to this runtime.
    runtime: Arc<tokio::runtime::Runtime>,
}

impl ReqwestHttpClient {
    fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .expect("failed to build http client");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to build http runtime");
        Self {
            http,
            user_agent: HeaderValue::from_static(USER_AGENT),
            runtime: Arc::new(runtime),
        }
    }
}

impl HttpClient for ReqwestHttpClient {
    fn type_name(&self) -> &'static str {
        "reqwest"
    }

    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn send(
        &self,
        request: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let http = self.http.clone();
        let (sender, receiver) = async_channel::bounded(1);

        self.runtime.spawn(async move {
            let result = async move {
                let (parts, mut body) = request.into_parts();
                let mut payload = Vec::new();
                body.read_to_end(&mut payload).await?;

                let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())?;
                let mut outgoing = http.request(method, parts.uri.to_string());
                for (name, value) in parts.headers.iter() {
                    outgoing = outgoing.header(name.as_str(), value.as_bytes());
                }
                if !payload.is_empty() {
                    outgoing = outgoing.body(payload);
                }

                let response = outgoing.send().await?;
                let status = response.status();
                let headers = response.headers().clone();
                let bytes = response.bytes().await?;

                let mut builder = Response::builder().status(status.as_u16());
                for (name, value) in headers.iter() {
                    builder = builder.header(name.as_str(), value.as_bytes());
                }
                Ok(builder.body(AsyncBody::from_bytes(bytes))?)
            }
            .await;
            let _ = sender.send(result).await;
        });

        async move {
            receiver
                .recv()
                .await
                .map_err(|_| anyhow::anyhow!("http request was dropped"))?
        }
        .boxed()
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }
}

fn push_unique(messages: &mut Vec<Message>, message: Message) {
    if messages.iter().any(|existing| existing.id == message.id) {
        return;
    }
    messages.push(message);
}

fn preview(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

struct FileBrowser {
    dir: PathBuf,
    entries: Vec<(PathBuf, bool)>,
    error: Option<String>,
}

struct ReplyTarget {
    message_id: String,
    author: String,
    preview: String,
}

struct VoiceMember {
    user_id: String,
    name: String,
    muted: bool,
}

struct MemberEntry {
    user_id: String,
    name: String,
    status: String,
    roles: Vec<String>,
}

fn normalize_status(status: &str) -> String {
    match status {
        "online" | "idle" | "dnd" | "offline" => status.to_string(),
        _ => "offline".to_string(),
    }
}

fn status_rank(status: &str) -> u8 {
    match status {
        "online" => 0,
        "idle" => 1,
        "dnd" => 2,
        _ => 3,
    }
}

fn status_color(status: &str) -> u32 {
    match status {
        "online" => 0x23a55a,
        "idle" => 0xf0b232,
        "dnd" => 0xf23f43,
        _ => 0x80848e,
    }
}

struct Rustcord {
    user: Option<User>,
    guilds: Vec<Guild>,
    dms: Vec<Channel>,
    channels: Vec<Channel>,
    selected_guild: Option<String>,
    selected_channel: Option<String>,
    messages: HashMap<String, Vec<Message>>,
    unread: HashMap<String, usize>,
    /// guild id -> voice channel id -> who is connected
    voice: HashMap<String, HashMap<String, Vec<VoiceMember>>>,
    /// guild id -> member id -> name/status, capped per guild
    members: HashMap<String, HashMap<String, MemberEntry>>,
    /// guild id -> role definitions, for colors
    roles: HashMap<String, Vec<Role>>,
    folders: Vec<GuildFolder>,
    collapsed_folders: HashSet<i64>,
    /// forum channel id -> posts (threads)
    forum_threads: HashMap<String, Vec<Channel>>,
    /// channel id -> when we last acked it, so acks stay under the rate limit
    last_ack: HashMap<String, Instant>,
    friends: Vec<Relationship>,
    friend_input: String,
    friend_focus: FocusHandle,
    /// guild id -> active threads, rendered under their parent channel
    threads: HashMap<String, Vec<Channel>>,
    friends_view: bool,
    search_open: bool,
    search_results: Option<(String, Vec<Message>)>,
    emoji_picker: bool,
    /// composer is in "type a path to upload" mode
    attach_open: bool,
    /// name, preview, channel id, when
    toast: Option<(String, String, String, Instant)>,
    browser: Option<FileBrowser>,
    /// channels fetched from the api this session; a disk-cached channel is
    /// shown immediately but still refreshed once
    fresh: HashSet<String>,
    dirty: bool,
    last_save: Instant,
    typing: HashMap<String, (String, Instant)>,
    selected_message: Option<String>,
    replying_to: Option<ReplyTarget>,
    editing: Option<(String, String)>,
    last_typing: Instant,
    input: String,
    /// byte index of the edit cursor inside `input`
    cursor: usize,
    input_focus: FocusHandle,
    messages_scroll: ScrollHandle,
    commands: Option<Sender<Command>>,
    status: String,
    error: Option<String>,
    loading: bool,
    login_open: bool,
    token_input: String,
    login_error: Option<String>,
    connecting: bool,
    /// bumped on every login/sign out so events from an old worker are ignored
    session: u64,
}

impl Rustcord {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input_focus = cx.focus_handle();
        let friend_focus = cx.focus_handle();
        window.focus(&input_focus);

        let (cached_messages, cached_unread) = store::Store::load().into_parts();

        let mut this = Self {
            user: None,
            guilds: Vec::new(),
            dms: Vec::new(),
            channels: Vec::new(),
            selected_guild: None,
            selected_channel: None,
            messages: cached_messages,
            unread: cached_unread,
            voice: HashMap::new(),
            members: HashMap::new(),
            roles: HashMap::new(),
            folders: Vec::new(),
            collapsed_folders: HashSet::new(),
            forum_threads: HashMap::new(),
            last_ack: HashMap::new(),
            friends: Vec::new(),
            friend_input: String::new(),
            friend_focus,
            threads: HashMap::new(),
            friends_view: false,
            search_open: false,
            search_results: None,
            emoji_picker: false,
            attach_open: false,
            toast: None,
            browser: None,
            fresh: HashSet::new(),
            dirty: false,
            last_save: Instant::now(),
            typing: HashMap::new(),
            selected_message: None,
            replying_to: None,
            editing: None,
            last_typing: Instant::now() - TYPING_THROTTLE,
            input: String::new(),
            cursor: 0,
            input_focus,
            messages_scroll: ScrollHandle::new(),
            commands: None,
            status: "offline".to_string(),
            error: None,
            loading: false,
            login_open: true,
            token_input: String::new(),
            login_error: None,
            connecting: false,
            session: 0,
        };

        if let Some(token) = load_token() {
            this.begin_login(token, cx);
        }

        // flush the cache even if the user stops touching the app
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
            let alive = this.update(cx, |this, _cx| {
                if this.dirty {
                    this.save_cache();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();

        this
    }

    /// (re)starts a discord session for `token`, replacing any worker that is
    /// already running. the login screen stays up until discord accepts the
    /// token, so a bad token can be retyped without restarting the app.
    fn begin_login(&mut self, token: String, cx: &mut Context<Self>) {
        let token = token.trim().to_string();
        if token.is_empty() {
            return;
        }

        let (command_tx, command_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();

        self.session += 1;
        let session = self.session;

        self.commands = Some(command_tx);
        self.voice.clear();
        self.members.clear();
        self.roles.clear();
        self.folders.clear();
        self.collapsed_folders.clear();
        self.forum_threads.clear();
        self.last_ack.clear();
        self.fresh.clear();
        self.friends.clear();
        self.threads.clear();
        self.friends_view = false;
        self.search_open = false;
        self.search_results = None;
        self.emoji_picker = false;
        self.attach_open = false;
        self.toast = None;
        self.browser = None;
        self.login_open = true;
        self.connecting = true;
        self.login_error = None;
        self.error = None;
        self.status = "connecting to discord...".to_string();

        discord::spawn_worker(token, command_rx, event_tx);

        let events = event_rx;
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this
                    .update(cx, |this, cx| {
                        if this.session != session {
                            return;
                        }
                        this.handle_event(event);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn submit_login(&mut self, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        let token = self.token_input.trim().to_string();
        if token.is_empty() {
            self.login_error = Some("paste your token first".to_string());
            return;
        }
        self.begin_login(token, cx);
    }

    fn logout(&mut self) {
        // dropping the command sender shuts the worker thread and its gateway down
        self.commands = None;
        self.session += 1;
        self.user = None;
        self.guilds.clear();
        self.dms.clear();
        self.channels.clear();
        self.selected_guild = None;
        self.selected_channel = None;
        self.messages.clear();
        self.unread.clear();
        self.fresh.clear();
        self.typing.clear();
        self.voice.clear();
        self.members.clear();
        self.last_ack.clear();
        self.selected_message = None;
        self.replying_to = None;
        self.editing = None;
        self.input.clear();
        self.cursor = 0;
        self.token_input.clear();
        self.login_open = true;
        self.login_error = None;
        self.error = None;
        self.loading = false;
        self.connecting = false;
        self.status = "signed out".to_string();
        self.save_cache();
    }

    fn mark_dirty(&mut self) {
        if self.last_save.elapsed() < Duration::from_secs(3) {
            self.dirty = true;
            return;
        }
        self.save_cache();
    }

    fn save_cache(&mut self) {
        self.dirty = false;
        self.last_save = Instant::now();
        store::Store::capture(&self.messages, &self.unread).save();
    }

    fn send_command(&self, command: Command) {
        let Some(commands) = self.commands.as_ref() else {
            return;
        };
        if commands.send_blocking(command).is_err() {
            // worker thread is gone; nothing useful to do here
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Ready(user) => {
                self.user = Some(user);
                self.login_open = false;
                self.connecting = false;
                self.login_error = None;
                self.status = "connected".to_string();
                self.error = None;
                self.loading = true;
                self.send_command(Command::FetchGuilds);
                self.send_command(Command::FetchPrivateChannels);
                self.send_command(Command::FetchRelationships);
                self.send_command(Command::FetchUserSettings);
            }
            Event::Guilds(guilds) => {
                self.guilds = guilds;
                self.loading = false;
            }
            Event::PrivateChannels(channels) => {
                self.dms = channels;
                if self.selected_guild.is_none() && self.selected_channel.is_none() {
                    if let Some(first) = self.dms.first() {
                        self.select_channel(first.id.clone());
                    }
                }
            }
            Event::Channels { guild_id, channels } => {
                if self.selected_guild.as_deref() == Some(guild_id.as_str()) {
                    self.channels = channels;
                    if self.selected_channel.is_none() {
                        if let Some(first) = self
                            .channels
                            .iter()
                            .find(|channel| channel.is_text_like())
                        {
                            self.select_channel(first.id.clone());
                        }
                    }
                }
            }
            Event::ChannelsChanged { guild_id } => {
                if self.selected_guild.as_deref() == Some(guild_id.as_str()) {
                    self.send_command(Command::FetchChannels(guild_id));
                }
            }
            Event::Messages {
                channel_id,
                mut messages,
            } => {
                let selected = self.selected_channel.as_deref() == Some(channel_id.as_str());
                // the cached copy may hold messages newer than the page we just
                // fetched (e.g. offlined for a while); keep those
                if let Some(cached) = self.messages.get(&channel_id) {
                    let ids: HashSet<String> =
                        messages.iter().map(|message| message.id.clone()).collect();
                    let newest = messages.last().map(|message| message.timestamp.clone());
                    for message in cached {
                        let newer = newest
                            .as_ref()
                            .map(|newest| message.timestamp.as_str() > newest.as_str())
                            .unwrap_or(true);
                        if newer && !ids.contains(&message.id) {
                            messages.push(message.clone());
                        }
                    }
                    messages.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
                }
                self.messages.insert(channel_id.clone(), messages);
                self.fresh.insert(channel_id.clone());
                self.unread.remove(&channel_id);
                if selected {
                    self.messages_scroll.scroll_to_bottom();
                    self.ack_current();
                }
                self.mark_dirty();
            }
            Event::OlderMessages {
                channel_id,
                messages,
            } => {
                let existing = self.messages.entry(channel_id).or_default();
                let mut seen: HashSet<String> =
                    existing.iter().map(|message| message.id.clone()).collect();
                let mut older: Vec<Message> = messages
                    .into_iter()
                    .filter(|message| seen.insert(message.id.clone()))
                    .collect();
                older.append(existing);
                *existing = older;
                self.mark_dirty();
            }
            Event::MessageCreated(message) => {
                let channel_id = message.channel_id.clone();
                let selected = self.selected_channel.as_deref() == Some(channel_id.as_str());
                let mine = self
                    .user
                    .as_ref()
                    .map(|user| user.id == message.author.id)
                    .unwrap_or(false);
                let author = message.author.display_name().to_string();
                let body = if message.content.trim().is_empty() {
                    message
                        .attachments
                        .first()
                        .map(|attachment| attachment.filename.clone())
                        .unwrap_or_else(|| "new message".to_string())
                } else {
                    preview(&message.content, 70)
                };

                // only grow a cache that was already loaded; an unloaded channel
                // gets its history (including this message) on first open
                if self.messages.contains_key(&channel_id) {
                    if let Some(messages) = self.messages.get_mut(&channel_id) {
                        push_unique(messages, message);
                    }
                } else if selected {
                    self.messages.insert(channel_id.clone(), vec![message]);
                }

                if selected {
                    self.messages_scroll.scroll_to_bottom();
                    self.ack_current();
                } else if !mine {
                    *self.unread.entry(channel_id.clone()).or_default() += 1;
                    let channel_name = self.channel_name_by_id(&channel_id);
                    self.toast = Some((
                        format!("{author} in {channel_name}"),
                        body,
                        channel_id.clone(),
                        Instant::now(),
                    ));
                }
                self.mark_dirty();
            }
            Event::MessageSent(message) => {
                let channel_id = message.channel_id.clone();
                let selected = self.selected_channel.as_deref() == Some(channel_id.as_str());
                let entry = self.messages.entry(channel_id).or_default();
                push_unique(entry, message);
                if selected {
                    self.messages_scroll.scroll_to_bottom();
                    self.ack_current();
                }
                self.mark_dirty();
            }
            Event::MessageUpdated(message) => {
                if let Some(messages) = self.messages.get_mut(&message.channel_id) {
                    if let Some(existing) = messages
                        .iter_mut()
                        .find(|existing| existing.id == message.id)
                    {
                        *existing = message;
                    }
                }
                self.mark_dirty();
            }
            Event::MessageDeleted {
                channel_id,
                message_id,
            } => {
                if let Some(messages) = self.messages.get_mut(&channel_id) {
                    messages.retain(|message| message.id != message_id);
                }
                self.mark_dirty();
                if self.selected_message.as_deref() == Some(message_id.as_str()) {
                    self.selected_message = None;
                }
                if self
                    .replying_to
                    .as_ref()
                    .map(|target| target.message_id.as_str())
                    == Some(message_id.as_str())
                {
                    self.replying_to = None;
                }
                if self
                    .editing
                    .as_ref()
                    .map(|(_, id)| id.as_str())
                    == Some(message_id.as_str())
                {
                    self.editing = None;
                    self.input.clear();
                }
            }
            Event::MessagesDeleted {
                channel_id,
                message_ids,
            } => {
                if let Some(messages) = self.messages.get_mut(&channel_id) {
                    messages.retain(|message| !message_ids.contains(&message.id));
                }
                self.mark_dirty();
            }
            Event::ReactionAdded {
                channel_id,
                message_id,
                emoji,
                user_id,
            } => {
                let mine =
                    user_id.as_deref() == self.user.as_ref().map(|user| user.id.as_str());
                let key = emoji.key();
                self.update_message(&channel_id, &message_id, |message| {
                    message.apply_reaction(&emoji, true);
                    if mine {
                        if let Some(reaction) = message
                            .reactions
                            .iter_mut()
                            .find(|reaction| reaction.emoji.key() == key)
                        {
                            reaction.reacted = true;
                        }
                    }
                });
                self.mark_dirty();
            }
            Event::ReactionRemoved {
                channel_id,
                message_id,
                emoji,
                user_id,
            } => {
                let mine =
                    user_id.as_deref() == self.user.as_ref().map(|user| user.id.as_str());
                let key = emoji.key();
                self.update_message(&channel_id, &message_id, |message| {
                    message.apply_reaction(&emoji, false);
                    if mine {
                        if let Some(reaction) = message
                            .reactions
                            .iter_mut()
                            .find(|reaction| reaction.emoji.key() == key)
                        {
                            reaction.reacted = false;
                        }
                    }
                });
                self.mark_dirty();
            }
            Event::ReactionsCleared {
                channel_id,
                message_id,
            } => {
                self.update_message(&channel_id, &message_id, |message| {
                    message.reactions.clear();
                });
                self.mark_dirty();
            }
            Event::VoiceStates { guild_id, states } => {
                let mut channels: HashMap<String, Vec<VoiceMember>> = HashMap::new();
                for state in states {
                    let Some(channel_id) = state.channel_id.clone() else {
                        continue;
                    };
                    let name = state
                        .display_name()
                        .unwrap_or_else(|| state.user_id.clone());
                    channels.entry(channel_id).or_default().push(VoiceMember {
                        user_id: state.user_id.clone(),
                        name,
                        muted: state.is_muted(),
                    });
                }
                self.voice.insert(guild_id, channels);
            }
            Event::VoiceStateUpdated(state) => {
                let Some(guild_id) = state.guild_id.clone() else {
                    // dm/group calls aren't listed in the sidebar
                    return;
                };
                let roster = self.voice.entry(guild_id).or_default();
                for members in roster.values_mut() {
                    members.retain(|member| member.user_id != state.user_id);
                }
                roster.retain(|_, members| !members.is_empty());
                if let Some(channel_id) = state.channel_id.clone() {
                    let name = state
                        .display_name()
                        .unwrap_or_else(|| state.user_id.clone());
                    roster.entry(channel_id).or_default().push(VoiceMember {
                        user_id: state.user_id.clone(),
                        name,
                        muted: state.is_muted(),
                    });
                }
            }
            Event::GuildMembers {
                guild_id,
                members,
                presences,
            } => {
                let mut roster: HashMap<String, MemberEntry> = HashMap::new();
                for member in members.into_iter().take(500) {
                    let Some(user) = member.user else {
                        continue;
                    };
                    let name = member
                        .nick
                        .filter(|nick| !nick.is_empty())
                        .unwrap_or_else(|| user.display_name().to_string());
                    roster.insert(
                        user.id.clone(),
                        MemberEntry {
                            user_id: user.id,
                            name,
                            status: "offline".to_string(),
                            roles: member.roles,
                        },
                    );
                }
                for presence in presences {
                    let entry =
                        roster
                            .entry(presence.user.id.clone())
                            .or_insert_with(|| MemberEntry {
                                user_id: presence.user.id.clone(),
                                name: presence.user.display_name().to_string(),
                                status: "offline".to_string(),
                                roles: Vec::new(),
                            });
                    entry.status = normalize_status(&presence.status);
                }
                self.members.insert(guild_id, roster);
            }
            Event::PresenceUpdated(presence) => {
                let Some(guild_id) = presence.guild_id.clone() else {
                    return;
                };
                let roster = self.members.entry(guild_id).or_default();
                let entry = roster
                    .entry(presence.user.id.clone())
                    .or_insert_with(|| MemberEntry {
                        user_id: presence.user.id.clone(),
                        name: presence.user.display_name().to_string(),
                        status: "offline".to_string(),
                        roles: Vec::new(),
                    });
                entry.status = normalize_status(&presence.status);
            }
            Event::MemberAdded { guild_id, member }
            | Event::MemberUpdated { guild_id, member } => {
                let Some(user) = member.user else {
                    return;
                };
                let name = member
                    .nick
                    .filter(|nick| !nick.is_empty())
                    .unwrap_or_else(|| user.display_name().to_string());
                let roster = self.members.entry(guild_id).or_default();
                let status = roster
                    .get(&user.id)
                    .map(|entry| entry.status.clone())
                    .unwrap_or_else(|| "offline".to_string());
                roster.insert(
                    user.id.clone(),
                    MemberEntry {
                        user_id: user.id,
                        name,
                        status,
                        roles: member.roles,
                    },
                );
            }
            Event::MemberRemoved { guild_id, user_id } => {
                if let Some(roster) = self.members.get_mut(&guild_id) {
                    roster.remove(&user_id);
                }
            }
            Event::ChannelAcked { .. } => {}
            Event::Relationships(relationships) => {
                self.friends = relationships;
            }
            Event::RelationshipsChanged => {
                self.send_command(Command::FetchRelationships);
            }
            Event::DmOpened(channel) => {
                let channel_id = channel.id.clone();
                if !self.dms.iter().any(|dm| dm.id == channel_id) {
                    self.dms.push(channel);
                }
                self.selected_guild = None;
                self.friends_view = false;
                self.channels.clear();
                self.select_channel(channel_id);
            }
            Event::SearchResults { query, messages } => {
                self.search_results = Some((query, messages));
            }
            Event::GuildRoles { guild_id, roles } => {
                self.roles.insert(guild_id, roles);
            }
            Event::GuildFolders(folders) => {
                self.folders = folders;
            }
            Event::ForumThreads { channel_id, threads } => {
                self.forum_threads.insert(channel_id, threads);
            }
            Event::ForumPostCreated(thread) => {
                let thread_id = thread.id.clone();
                if let Some(guild_id) = self.selected_guild.clone() {
                    self.threads
                        .entry(guild_id)
                        .or_default()
                        .push(thread.clone());
                    if let Some(parent) = thread.parent_id.clone() {
                        self.forum_threads
                            .entry(parent)
                            .or_default()
                            .push(thread.clone());
                    }
                    self.select_channel(thread_id);
                }
            }
            Event::Threads { guild_id, threads } => {
                self.threads.insert(guild_id, threads);
            }
            Event::ThreadUpserted { guild_id, thread } => {
                let list = self.threads.entry(guild_id).or_default();
                if let Some(existing) = list.iter_mut().find(|item| item.id == thread.id) {
                    *existing = thread;
                } else {
                    list.push(thread);
                }
            }
            Event::ThreadRemoved { guild_id, thread_id } => {
                if let Some(list) = self.threads.get_mut(&guild_id) {
                    list.retain(|thread| thread.id != thread_id);
                }
            }
            Event::Typing {
                channel_id,
                user_id,
            } => {
                if self.user.as_ref().map(|user| user.id.as_str()) == Some(user_id.as_str()) {
                    return;
                }
                let name = self
                    .messages
                    .get(&channel_id)
                    .and_then(|messages| {
                        messages
                            .iter()
                            .rev()
                            .find(|message| message.author.id == user_id)
                            .map(|message| message.author.display_name().to_string())
                    })
                    .or_else(|| {
                        self.dms
                            .iter()
                            .flat_map(|channel| channel.recipients.iter())
                            .find(|user| user.id == user_id)
                            .map(|user| user.display_name().to_string())
                    })
                    .unwrap_or_else(|| "someone".to_string());
                self.typing.insert(channel_id, (name, Instant::now()));
            }
            Event::Error(err) => {
                self.loading = false;
                if self.login_open {
                    self.connecting = false;
                    self.login_error = Some(err);
                    self.commands = None;
                } else {
                    self.error = Some(err);
                }
            }
            Event::LoginFailed(err) => {
                self.connecting = false;
                self.login_error = Some(err);
                self.status = "offline".to_string();
                // stop the half-started worker so a retry gets a clean one
                self.commands = None;
            }
            Event::Status(status) => {
                if !self.login_open {
                    self.status = status;
                }
            }
        }
    }

    fn update_message(&mut self, channel_id: &str, message_id: &str, update: impl FnOnce(&mut Message)) {
        if let Some(messages) = self.messages.get_mut(channel_id) {
            if let Some(message) = messages
                .iter_mut()
                .find(|message| message.id == message_id)
            {
                update(message);
            }
        }
    }

    fn select_channel(&mut self, channel_id: String) {
        if self.selected_channel.as_deref() == Some(channel_id.as_str()) {
            return;
        }
        self.selected_channel = Some(channel_id.clone());
        self.friends_view = false;
        self.search_open = false;
        self.search_results = None;
        self.selected_message = None;
        self.replying_to = None;
        self.cancel_edit();
        self.unread.remove(&channel_id);
        self.typing.remove(&channel_id);
        let forum = self
            .channels
            .iter()
            .chain(self.threads.values().flatten())
            .find(|channel| channel.id == channel_id)
            .map(Channel::is_forum)
            .unwrap_or(false);
        if forum {
            if !self.forum_threads.contains_key(&channel_id) {
                self.send_command(Command::FetchForumThreads(channel_id.clone()));
            }
        } else if !self.fresh.contains(&channel_id) {
            // cached channels show immediately but still refresh once
            self.send_command(Command::FetchMessages {
                channel_id: channel_id.clone(),
                limit: HISTORY_PAGE,
            });
        }
        if !forum && self.messages.contains_key(&channel_id) {
            self.messages_scroll.scroll_to_bottom();
            self.ack_current();
        }
        self.mark_dirty();
    }

    /// Tells discord the channel is read so badges clear on other clients.
    /// Throttled per channel, discord rate limits acks.
    fn ack_current(&mut self) {
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        let Some(message_id) = self
            .messages
            .get(&channel_id)
            .and_then(|messages| messages.last())
            .map(|message| message.id.clone())
        else {
            return;
        };
        let recent = self
            .last_ack
            .get(&channel_id)
            .map(|at| at.elapsed() < Duration::from_secs(5))
            .unwrap_or(false);
        if recent {
            return;
        }
        self.last_ack.insert(channel_id.clone(), Instant::now());
        self.send_command(Command::AckChannel {
            channel_id,
            message_id,
        });
    }

    fn select_guild(&mut self, guild_id: String) {
        if self.selected_guild.as_deref() == Some(guild_id.as_str()) {
            return;
        }
        self.selected_guild = Some(guild_id.clone());
        self.friends_view = false;
        self.search_open = false;
        self.search_results = None;
        self.selected_channel = None;
        self.selected_message = None;
        self.replying_to = None;
        self.cancel_edit();
        self.channels.clear();
        self.send_command(Command::FetchChannels(guild_id));
    }

    fn select_dms(&mut self) {
        if self.selected_guild.is_none() && !self.friends_view {
            return;
        }
        self.selected_guild = None;
        self.friends_view = false;
        self.search_open = false;
        self.search_results = None;
        self.selected_channel = None;
        self.selected_message = None;
        self.replying_to = None;
        self.cancel_edit();
        self.channels.clear();
        if let Some(first) = self.dms.first() {
            self.select_channel(first.id.clone());
        }
    }

    fn load_older(&mut self) {
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        let Some(before) = self
            .messages
            .get(&channel_id)
            .and_then(|messages| messages.first())
            .map(|message| message.id.clone())
        else {
            return;
        };
        self.send_command(Command::FetchOlderMessages {
            channel_id,
            before,
            limit: HISTORY_PAGE,
        });
    }

    fn selected_message(&self) -> Option<&Message> {
        let channel_id = self.selected_channel.as_ref()?;
        let message_id = self.selected_message.as_ref()?;
        self.messages
            .get(channel_id)?
            .iter()
            .find(|message| &message.id == message_id)
    }

    fn is_own(&self, message: &Message) -> bool {
        self.user
            .as_ref()
            .map(|user| user.id == message.author.id)
            .unwrap_or(false)
    }

    fn reply_to(&mut self, message: &Message) {
        self.editing = None;
        self.input.clear();
        self.cursor = 0;
        let body = if message.content.trim().is_empty() {
            message
                .attachments
                .first()
                .map(|attachment| attachment.filename.clone())
                .unwrap_or_else(|| "message".to_string())
        } else {
            message.content.clone()
        };
        self.replying_to = Some(ReplyTarget {
            message_id: message.id.clone(),
            author: message.author.display_name().to_string(),
            preview: preview(&body, 80),
        });
    }

    fn start_edit(&mut self, message: &Message) {
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        self.replying_to = None;
        self.editing = Some((channel_id, message.id.clone()));
        // an edit must not smuggle control chars into the field
        self.input = format::typable(&message.content);
        self.cursor = self.input.len();
        self.trace_buffer("start_edit");
    }

    fn cancel_edit(&mut self) {
        if self.editing.take().is_some() {
            self.input.clear();
            self.cursor = 0;
        }
    }

    fn delete_message(&mut self, message: &Message) {
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        self.send_command(Command::DeleteMessage {
            channel_id,
            message_id: message.id.clone(),
        });
    }

    fn toggle_reaction(&mut self, message_id: &str, emoji: String, reacted: bool) {
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        let message_id = message_id.to_string();
        let command = if reacted {
            Command::RemoveReaction {
                channel_id,
                message_id,
                emoji,
            }
        } else {
            Command::AddReaction {
                channel_id,
                message_id,
                emoji,
            }
        };
        self.send_command(command);
    }

    fn add_default_reaction(&mut self, message: &Message) {
        self.add_reaction(&message.id, "👍");
    }

    fn run_search(&mut self) {
        let query = self.input.trim().to_string();
        if query.is_empty() {
            return;
        }
        let guild_id = self.selected_guild.clone();
        let channel_id = if guild_id.is_none() {
            self.selected_channel.clone()
        } else {
            None
        };
        self.input.clear();
        self.cursor = 0;
        self.send_command(Command::Search {
            guild_id,
            channel_id,
            query,
        });
    }

    fn toggle_search(&mut self) {
        self.search_open = !self.search_open;
        self.search_results = None;
        self.input.clear();
        self.cursor = 0;
    }

    fn maybe_send_typing(&mut self) {
        if self.editing.is_some() {
            return;
        }
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        if self.last_typing.elapsed() < TYPING_THROTTLE {
            return;
        }
        self.last_typing = Instant::now();
        self.send_command(Command::SendTyping(channel_id));
    }

    fn on_login_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        Self::trace_key("login", event);
        let keystroke = &event.keystroke;
        let paste = (keystroke.modifiers.control || keystroke.modifiers.platform)
            && keystroke.key == "v";

        if paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                // tokens are one long word; pasting replaces whatever is there
                let token: String = format::typable(&text).split_whitespace().collect();
                if !token.is_empty() {
                    self.token_input = token;
                }
            }
        } else {
            match keystroke.key.as_str() {
                "enter" => {
                    self.submit_login(cx);
                    cx.notify();
                    return;
                }
                "backspace" => {
                    self.token_input.pop();
                }
                _ => {
                    if let Some(text) = keystroke.key_char.as_ref() {
                        if !keystroke.modifiers.control && !keystroke.modifiers.platform {
                            self.token_input.push_str(&format::typable(text));
                        }
                    }
                }
            }
        }
        cx.notify();
    }


    /// Opt-in trace for input bugs: RUSTCORD_DEBUG_KEYS=1.
    /// logs what the platform actually handed us, including key repeat.
    fn trace_key(which: &str, event: &KeyDownEvent) {
        if std::env::var_os("RUSTCORD_DEBUG_KEYS").is_none() {
            return;
        }
        let keystroke = &event.keystroke;
        let chars: String = keystroke
            .key_char
            .as_deref()
            .unwrap_or_default()
            .chars()
            .map(|c| format!("{:04x}", c as u32))
            .collect::<Vec<_>>()
            .join(" ");
        eprintln!(
            "[{which}] key={:?} held={} ctrl={} shift={} char=[{chars}]",
            keystroke.key,
            event.is_held,
            keystroke.modifiers.control,
            keystroke.modifiers.shift,
        );
    }

    /// Emits the composer buffer whenever it changes. any text that shows up
    /// in the field without a matching lineage line came from somewhere we
    /// haven't traced yet.
    fn trace_buffer(&self, origin: &str) {
        if std::env::var_os("RUSTCORD_DEBUG_KEYS").is_none() {
            return;
        }
        let hex: String = self
            .input
            .chars()
            .take(40)
            .map(|c| format!("{:04x}", c as u32))
            .collect::<Vec<_>>()
            .join(" ");
        let line = format!(
            "[buffer] {origin} len={} cursor={} [{hex}]",
            self.input.len(),
            self.cursor
        );
        eprintln!("{line}");
        // also append to a file so it survives a closed terminal
        if let Some(dir) = store::cache_dir() {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("debug.log"))
            {
                use std::io::Write as _;
                let _ = writeln!(file, "{line}");
            }
        }
    }

    fn insert_input(&mut self, text: &str) {
        let text = format::typable(text);
        let text = text.as_str();
        self.cursor = self.cursor.min(self.input.len());
        self.input.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.trace_buffer("insert_input");
    }

    fn submit_friend_request(&mut self) {
        let target = self.friend_input.trim().to_string();
        if target.is_empty() {
            return;
        }
        self.send_command(Command::SendFriendRequest(target));
        self.friend_input.clear();
    }

    fn on_friend_key(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::trace_key("friend", event);
        let keystroke = &event.keystroke;
        let paste = (keystroke.modifiers.control || keystroke.modifiers.platform)
            && keystroke.key == "v";
        if paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.friend_input.push_str(text.trim());
            }
        } else {
            match keystroke.key.as_str() {
                "enter" => self.submit_friend_request(),
                "backspace" => {
                    self.friend_input.pop();
                }
                "escape" => self.friend_input.clear(),
                _ => {
                    if let Some(text) = keystroke.key_char.as_ref() {
                        if !keystroke.modifiers.control && !keystroke.modifiers.platform {
                            self.friend_input.push_str(&format::typable(text));
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    fn prev_boundary(&self) -> usize {
        self.input[..self.cursor.min(self.input.len())]
            .char_indices()
            .next_back()
            .map(|(index, _)| index)
            .unwrap_or(0)
    }

    fn next_boundary(&self) -> usize {
        let cursor = self.cursor.min(self.input.len());
        self.input[cursor..]
            .chars()
            .next()
            .map(|c| cursor + c.len_utf8())
            .unwrap_or(self.input.len())
    }

    fn on_composer_key(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::trace_key("composer", event);
        let keystroke = &event.keystroke;
        // auto-repeat re-delivers the same key many times a second; treating
        // each one as a fresh character is how a field fills with garbage.
        let repeat = event.is_held && keystroke.key_char.is_some();
        let paste = (keystroke.modifiers.control || keystroke.modifiers.platform)
            && keystroke.key == "v";

        if paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.insert_input(&text);
            }
            self.maybe_send_typing();
        } else {
            match keystroke.key.as_str() {
                "enter" => {
                    if keystroke.modifiers.shift {
                        self.insert_input("\n");
                    } else {
                        self.send_input();
                        cx.notify();
                        return;
                    }
                }
                "escape" => {
                    if self.search_open {
                        self.search_open = false;
                        self.search_results = None;
                        self.input.clear();
                        self.cursor = 0;
                    } else if self.attach_open {
                        self.attach_open = false;
                        self.input.clear();
                        self.cursor = 0;
                    } else if self.emoji_picker {
                        self.emoji_picker = false;
                    } else {
                        self.cancel_edit();
                        self.replying_to = None;
                        self.selected_message = None;
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    let start = self.prev_boundary();
                    self.input.replace_range(start..self.cursor.min(self.input.len()), "");
                    self.cursor = start;
                }
                "delete" => {
                    let end = self.next_boundary();
                    self.input.replace_range(self.cursor.min(self.input.len())..end, "");
                }
                "left" => self.cursor = self.prev_boundary(),
                "right" => self.cursor = self.next_boundary(),
                "home" => self.cursor = 0,
                "end" => self.cursor = self.input.len(),
                "space" => self.insert_input(" "),
                _ => {
                    if repeat {
                        return;
                    }
                    if let Some(text) = keystroke.key_char.as_ref() {
                        if !keystroke.modifiers.control && !keystroke.modifiers.platform {
                            self.insert_input(text);
                        }
                    }
                }
            }
            if !self.input.is_empty() {
                self.maybe_send_typing();
            }
        }
        cx.notify();
    }

    fn send_input(&mut self) {
        if self.attach_open {
            let path = self.input.trim().to_string();
            let Some(channel_id) = self.selected_channel.clone() else {
                return;
            };
            if path.is_empty() {
                return;
            }
            self.input.clear();
            self.cursor = 0;
            self.attach_open = false;
            self.send_command(Command::UploadFile { channel_id, path });
            return;
        }
        if self.search_open {
            self.run_search();
            return;
        }
        if let Some((forum_id, is_forum)) = self
            .current_channel()
            .map(|channel| (channel.id.clone(), channel.is_forum()))
        {
            if is_forum {
                let content = self.input.trim().to_string();
                if content.is_empty() {
                    return;
                }
                let name: String = content.chars().take(48).collect();
                self.input.clear();
                self.cursor = 0;
                self.send_command(Command::CreateForumPost {
                    channel_id: forum_id,
                    name,
                    content,
                });
                return;
            }
        }
        let content = self.input.trim().to_string();
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        if content.is_empty() {
            return;
        }
        self.input.clear();
        self.cursor = 0;

        if let Some((edit_channel, message_id)) = self.editing.take() {
            if edit_channel == channel_id {
                self.send_command(Command::EditMessage {
                    channel_id,
                    message_id,
                    content,
                });
                return;
            }
        }

        let reply_to = self.replying_to.take().map(|target| target.message_id);
        self.selected_message = None;
        self.send_command(Command::SendMessage {
            channel_id,
            content,
            reply_to,
        });
    }

    fn current_channel(&self) -> Option<&Channel> {
        let selected = self.selected_channel.as_ref()?;
        if let Some(guild_id) = self.selected_guild.as_ref() {
            if let Some(channel) = self.channels.iter().find(|channel| &channel.id == selected) {
                return Some(channel);
            }
            return self
                .threads
                .get(guild_id)
                .and_then(|threads| threads.iter().find(|thread| &thread.id == selected));
        }
        self.dms
            .iter()
            .find(|channel| &channel.id == selected)
    }

    fn current_channel_name(&self) -> Option<String> {
        self.current_channel().map(Channel::display_name)
    }

    /// Highest-position colored role the member has, if any.
    fn member_color(&self, guild_id: Option<&str>, user_id: &str) -> Option<u32> {
        let guild_id = guild_id?;
        let entry = self.members.get(guild_id)?.get(user_id)?;
        let roles = self.roles.get(guild_id)?;
        entry
            .roles
            .iter()
            .filter_map(|role_id| roles.iter().find(|role| &role.id == role_id))
            .filter(|role| role.color != 0)
            .max_by_key(|role| role.position)
            .map(|role| role.color)
    }

    fn channel_name_by_id(&self, channel_id: &str) -> String {
        self.channels
            .iter()
            .chain(self.dms.iter())
            .chain(self.threads.values().flatten())
            .find(|channel| channel.id == channel_id)
            .map(Channel::display_name)
            .unwrap_or_else(|| "channel".to_string())
    }

    fn add_reaction(&mut self, message_id: &str, emoji: &str) {
        let Some(channel_id) = self.selected_channel.clone() else {
            return;
        };
        self.send_command(Command::AddReaction {
            channel_id,
            message_id: message_id.to_string(),
            emoji: emoji.to_string(),
        });
    }

    fn names_for(&self, channel_id: &str) -> Names {
        let mut names = Names::default();
        for channel in self.channels.iter().chain(self.dms.iter()) {
            names
                .channels
                .insert(channel.id.clone(), channel.display_name());
        }
        if let Some(messages) = self.messages.get(channel_id) {
            for message in messages {
                names.users.insert(
                    message.author.id.clone(),
                    message.author.display_name().to_string(),
                );
                for user in &message.mentions {
                    names
                        .users
                        .insert(user.id.clone(), user.display_name().to_string());
                }
                if let Some(referenced) = message.referenced_message.as_ref() {
                    names.users.insert(
                        referenced.author.id.clone(),
                        referenced.author.display_name().to_string(),
                    );
                }
            }
        }
        names
    }

    fn render_login(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.input_focus.is_focused(window);
        let busy = self.connecting;
        let masked: String = "*".repeat(self.token_input.chars().count().min(48));

        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .bg(rgb(BG_MAIN))
            .text_color(rgb(TEXT))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(440.))
                    .gap_3()
                    .p_6()
                    .rounded_lg()
                    .bg(rgb(BG_SIDEBAR))
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child("rustcord"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child("paste your discord user token to sign in."),
                    )
                    .when_some(self.login_error.clone(), |this, error| {
                        this.child(div().text_sm().text_color(rgb(DANGER)).child(error))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(BG_INPUT))
                            .track_focus(&self.input_focus)
                            .on_key_down(cx.listener(Self::on_login_key))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &gpui::MouseDownEvent, window, _cx| {
                                    window.focus(&this.input_focus);
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(if self.token_input.is_empty() {
                                        rgb(MUTED)
                                    } else {
                                        rgb(TEXT)
                                    })
                                    .child(if self.token_input.is_empty() {
                                        "token (ctrl+v to paste)".to_string()
                                    } else {
                                        masked
                                    }),
                            )
                            .when(focused, |this| {
                                this.child(div().w(px(2.)).h(px(16.)).bg(rgb(TEXT)))
                            }),
                    )
                    .child(
                        div()
                            .id("login-button")
                            .flex()
                            .items_center()
                            .justify_center()
                            .py_2()
                            .rounded_md()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .when(busy, |this| this.bg(rgb(BG_HOVER)))
                            .when(!busy, |this| {
                                this.bg(rgb(ACCENT)).hover(|style| style.bg(rgb(0x4752c4)))
                            })
                            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, cx| {
                                this.submit_login(cx);
                                cx.notify();
                            }))
                            .child(if busy { "connecting..." } else { "login" }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("the token is only sent to discord and is not saved. a rejected token just brings you back here."),
                    ),
            )
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dm_selected = self.selected_guild.is_none();

        div()
            .flex()
            .flex_col()
            .w(px(72.))
            .h_full()
            .py_3()
            .gap_2()
            .items_center()
            .bg(rgb(BG_RAIL))
            .child(
                div()
                    .id("dm-button")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(48.))
                    .rounded_full()
                    .when(dm_selected, |this| this.bg(rgb(ACCENT)))
                    .when(!dm_selected, |this| this.bg(rgb(BG_SIDEBAR)))
                    .text_color(rgb(TEXT))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(ACCENT)))
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, _cx| {
                        this.select_dms();
                    }))
                    .child("DM"),
            )
            .child(div().w(px(32.)).h(px(1.)).bg(rgb(0x35373c)))
            .children(self.rail_items(cx))
    }

    fn render_guild_button(&self, guild: &Guild, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected_guild.as_deref() == Some(guild.id.as_str());
        let guild_id = guild.id.clone();
        let guild_button_id = SharedString::from(format!("guild-{guild_id}"));
        div()
            .id(guild_button_id)
            .flex()
            .items_center()
            .justify_center()
            .size(px(48.))
            .rounded_full()
            .when(selected, |this| this.bg(rgb(ACCENT)))
            .when(!selected, |this| this.bg(rgb(BG_SIDEBAR)))
            .text_color(rgb(TEXT))
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .cursor_pointer()
            .hover(|style| style.bg(rgb(ACCENT)))
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                this.select_guild(guild_id.clone());
            }))
            .overflow_hidden()
            .child(match guild.icon_url(96) {
                Some(url) => div().child(img(url).size(px(48.))).into_any_element(),
                None => div()
                    .child(if guild.initials().is_empty() {
                        "?".to_string()
                    } else {
                        guild.initials()
                    })
                    .into_any_element(),
            })
            .into_any_element()
    }

    fn rail_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut items: Vec<AnyElement> = Vec::new();
        let mut placed: HashSet<String> = HashSet::new();

        for folder in &self.folders {
            let guilds: Vec<&Guild> = folder
                .guild_ids
                .iter()
                .filter_map(|id| self.guilds.iter().find(|guild| &guild.id == id))
                .collect();
            if guilds.is_empty() {
                continue;
            }
            for guild in &guilds {
                placed.insert(guild.id.clone());
            }

            let collapsed = folder
                .id
                .map(|id| self.collapsed_folders.contains(&id))
                .unwrap_or(false);
            let folder_id = folder.id;
            let label = folder
                .name
                .as_deref()
                .filter(|name| !name.is_empty())
                .map(|name| name.chars().next().unwrap_or('?').to_uppercase().to_string())
                .unwrap_or_else(|| "▣".to_string());
            let tint = folder.color.filter(|color| *color != 0).unwrap_or(BG_SIDEBAR);
            items.push(
                div()
                    .id(SharedString::from(format!("folder-{:?}", folder.id)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(48.))
                    .rounded_lg()
                    .bg(rgb(tint))
                    .text_color(rgb(TEXT))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(BG_HOVER)))
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                        if let Some(id) = folder_id {
                            if !this.collapsed_folders.remove(&id) {
                                this.collapsed_folders.insert(id);
                            }
                        }
                    }))
                    .child(label)
                    .into_any_element(),
            );

            if !collapsed {
                for guild in guilds {
                    items.push(self.render_guild_button(guild, cx));
                }
            }
        }

        for guild in self
            .guilds
            .iter()
            .filter(|guild| !placed.contains(&guild.id))
        {
            items.push(self.render_guild_button(guild, cx));
        }

        items
    }

    fn render_channel_row(
        &self,
        channel_id: &str,
        label: String,
        selected: bool,
        unread: usize,
        muted: bool,
        openable: bool,
        prefix: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel_id.to_string();
        div()
            .id(SharedString::from(format!("channel-{channel_id}")))
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_sm()
            .text_sm()
            .text_color(if selected {
                rgb(0xffffff)
            } else if muted {
                rgb(0x6d6f78)
            } else {
                rgb(MUTED)
            })
            .when(selected, |this| this.bg(rgb(BG_HOVER)))
            .when(unread > 0 && !selected, |this| {
                this.text_color(rgb(TEXT)).font_weight(FontWeight::BOLD)
            })
            .when(openable, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgb(BG_HOVER)).text_color(rgb(TEXT)))
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                        this.select_channel(id.clone());
                    }))
            })
            .child(prefix.unwrap_or_default())
            .child(div().flex_1().child(label))
            .when(unread > 0, |this| {
                this.child(
                    div()
                        .px_1()
                        .rounded_full()
                        .bg(rgb(ACCENT))
                        .text_color(rgb(0xffffff))
                        .text_xs()
                        .child(format!("{unread}")),
                )
            })
            .into_any_element()
    }

    fn render_channels(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match self.selected_guild.as_ref() {
            Some(guild_id) => self
                .guilds
                .iter()
                .find(|guild| &guild.id == guild_id)
                .map(|guild| guild.name.clone())
                .unwrap_or_else(|| "server".to_string()),
            None => "direct messages".to_string(),
        };

        let mut rows: Vec<AnyElement> = Vec::new();

        if self.selected_guild.is_some() {
            let mut sections: Vec<(Option<String>, Vec<&Channel>)> = Vec::new();
            let mut categories: Vec<&Channel> = self
                .channels
                .iter()
                .filter(|channel| channel.is_category())
                .collect();
            categories.sort_by_key(|channel| channel.position.unwrap_or(i64::MAX));

            let mut grouped: HashSet<String> = HashSet::new();
            for category in categories {
                let children: Vec<&Channel> = self
                    .channels
                    .iter()
                    .filter(|channel| channel.parent_id.as_deref() == Some(category.id.as_str()))
                    .filter(|channel| !channel.is_category())
                    .collect();
                grouped.insert(category.id.clone());
                sections.push((
                    Some(category.display_name().to_uppercase()),
                    children,
                ));
            }

            let orphans: Vec<&Channel> = self
                .channels
                .iter()
                .filter(|channel| !channel.is_category())
                .filter(|channel| {
                    channel
                        .parent_id
                        .as_ref()
                        .map(|parent| !grouped.contains(parent))
                        .unwrap_or(true)
                })
                .collect();
            if !orphans.is_empty() {
                sections.insert(0, (None, orphans));
            }

            for (header, channels) in sections {
                if let Some(header) = header {
                    rows.push(
                        div()
                            .px_2()
                            .pt_3()
                            .pb_1()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(MUTED))
                            .child(header)
                            .into_any_element(),
                    );
                }
                for channel in channels {
                    let selected =
                        self.selected_channel.as_deref() == Some(channel.id.as_str());
                    let unread = self.unread.get(&channel.id).copied().unwrap_or(0);
                    let label = channel.display_name();
                    let muted = channel.is_voice() || channel.kind == ChannelKind::Thread;
                    let prefix = Some(format!("{} ", channel.sigil()));
                    rows.push(self.render_channel_row(
                        &channel.id,
                        label,
                        selected,
                        unread,
                        muted,
                        channel.is_text_like(),
                        prefix,
                        cx,
                    ));

                    if let Some(guild_id) = self.selected_guild.as_ref() {
                        if let Some(threads) = self.threads.get(guild_id) {
                            for thread in threads
                                .iter()
                                .filter(|thread| {
                                    thread.parent_id.as_deref() == Some(channel.id.as_str())
                                })
                            {
                                let selected =
                                    self.selected_channel.as_deref() == Some(thread.id.as_str());
                                let unread =
                                    self.unread.get(&thread.id).copied().unwrap_or(0);
                                rows.push(self.render_channel_row(
                                    &thread.id,
                                    thread.display_name(),
                                    selected,
                                    unread,
                                    true,
                                    true,
                                    Some("└ ".to_string()),
                                    cx,
                                ));
                            }
                        }
                    }

                    if channel.is_voice() {
                        if let Some(members) = self
                            .selected_guild
                            .as_ref()
                            .and_then(|guild_id| self.voice.get(guild_id))
                            .and_then(|channels| channels.get(&channel.id))
                        {
                            for member in members {
                                rows.push(
                                    div()
                                        .pl_6()
                                        .pr_2()
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .child(if member.muted {
                                            format!("{} (muted)", member.name)
                                        } else {
                                            member.name.clone()
                                        })
                                        .into_any_element(),
                                );
                            }
                        }
                    }
                }
            }
        } else {
            let pending = self.friends.iter().filter(|friend| friend.is_incoming()).count();
            rows.push(
                div()
                    .id("friends-row")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_sm()
                    .text_color(if self.friends_view {
                        rgb(0xffffff)
                    } else {
                        rgb(MUTED)
                    })
                    .when(self.friends_view, |this| this.bg(rgb(BG_HOVER)))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(BG_HOVER)).text_color(rgb(TEXT)))
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, _cx| {
                        this.friends_view = true;
                        this.selected_channel = None;
                        this.search_open = false;
                        this.search_results = None;
                    }))
                    .child("friends")
                    .when(pending > 0, |this| {
                        this.child(
                            div()
                                .px_1()
                                .rounded_full()
                                .bg(rgb(DANGER))
                                .text_color(rgb(0xffffff))
                                .text_xs()
                                .child(format!("{pending}")),
                        )
                    })
                    .into_any_element(),
            );
            for channel in &self.dms {
                let selected = self.selected_channel.as_deref() == Some(channel.id.as_str());
                let unread = self.unread.get(&channel.id).copied().unwrap_or(0);
                rows.push(self.render_channel_row(
                    &channel.id,
                    channel.display_name(),
                    selected,
                    unread,
                    false,
                    true,
                    Some("@ ".to_string()),
                    cx,
                ));
            }
        }

        div()
            .flex()
            .flex_col()
            .w(px(240.))
            .h_full()
            .bg(rgb(BG_SIDEBAR))
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BG_RAIL))
                    .text_color(rgb(TEXT))
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child(title),
            )
            .child(
                div()
                    .id("channels")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .p_2()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(BG_RAIL))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(div().flex_1().child(match self.user.as_ref() {
                        Some(user) => format!("{}  ·  {}", user.display_name(), self.status),
                        None => self.status.clone(),
                    }))
                    .child(
                        div()
                            .id("logout-button")
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgb(DANGER)))
                            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, _cx| {
                                this.logout();
                            }))
                            .child("sign out"),
                    ),
            )
    }

    fn render_message(
        &self,
        message: &Message,
        compact: bool,
        names: &Names,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message_id = message.id.clone();
        let selected = self.selected_message.as_deref() == Some(message_id.as_str());
        let color = self
            .member_color(self.selected_guild.as_deref(), &message.author.id)
            .unwrap_or_else(|| author_color(&message.author.id));

        let mut text_style = window.text_style();
        text_style.color = rgb(TEXT).into();
        text_style.font_weight = FontWeight::NORMAL;
        let (content, highlights) = format::render(&message.content, names);

        let mut column = div().flex().flex_col().w_full().gap_1();

        if let Some(referenced) = message.referenced_message.as_ref() {
            let author = referenced.author.display_name().to_string();
            let body = if referenced.content.trim().is_empty() {
                "[attachment]".to_string()
            } else {
                preview(&referenced.content, 90)
            };
            column = column.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(div().w(px(18.)).child("↳"))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(author_color(&referenced.author.id)))
                            .child(author),
                    )
                    .child(div().flex_1().child(body)),
            );
        }

        if !message.content.trim().is_empty() {
            let body = if format::has_custom_emoji(&content) {
                self.render_rich_content(&content, &highlights, &text_style)
            } else {
                StyledText::new(content)
                    .with_default_highlights(&text_style, highlights)
                    .into_any_element()
            };
            column = column.child(div().text_sm().child(body));
        }

        for attachment in &message.attachments {
            if attachment.is_image() && !attachment.url.is_empty() {
                column = column.child(
                    div()
                        .max_w(px(420.))
                        .rounded_sm()
                        .overflow_hidden()
                        .child(
                            img(attachment.url.clone())
                                .max_w(px(420.))
                                .max_h(px(320.)),
                        ),
                );
            }
            let label = if attachment.is_image() {
                format!(
                    "[image] {}  ·  {}",
                    attachment.filename,
                    attachment.human_size()
                )
            } else {
                format!(
                    "[file] {}  ·  {}",
                    attachment.filename,
                    attachment.human_size()
                )
            };
            column = column.child(
                div()
                    .text_sm()
                    .text_color(rgb(LINK))
                    .child(label),
            );
        }

        for embed in &message.embeds {
            column = column.child(self.render_embed(embed, names, window));
        }

        if !message.reactions.is_empty() {
            let mut chips: Vec<AnyElement> = Vec::new();
            for reaction in &message.reactions {
                let emoji = reaction.emoji.clone();
                let reacted = reaction.reacted;
                let key = emoji.key();
                let target_id = message_id.clone();
                chips.push(
                    div()
                        .id(SharedString::from(format!(
                            "reaction-{}-{}",
                            message_id,
                            emoji.key()
                        )))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(if reacted {
                            rgb(ACCENT)
                        } else {
                            rgb(BG_RAIL)
                        })
                        .when(reacted, |this| this.bg(rgb(0x3c3f45)))
                        .when(!reacted, |this| this.bg(rgb(BG_EMBED)))
                        .text_xs()
                        .text_color(if reacted { rgb(0xffffff) } else { rgb(MUTED) })
                        .cursor_pointer()
                        .hover(|style| style.border_color(rgb(ACCENT)))
                        .on_click(cx.listener(
                            move |this, _: &gpui::ClickEvent, _window, _cx| {
                                this.toggle_reaction(&target_id, key.clone(), reacted);
                            },
                        ))
                        .child(match emoji.id.as_deref() {
                            Some(id) if !id.is_empty() => div()
                                .child(
                                    img(format!(
                                        "https://cdn.discordapp.com/emojis/{id}.png?size=24"
                                    ))
                                    .size(px(16.)),
                                )
                                .into_any_element(),
                            _ => div().child(emoji.label()).into_any_element(),
                        })
                        .child(format!("{}", reaction.count))
                        .into_any_element(),
                );
            }
            column = column.child(div().flex().flex_row().flex_wrap().gap_1().children(chips));
        }

        let mut row = div()
            .id(SharedString::from(format!("message-{message_id}")))
            .flex()
            .flex_row()
            .w_full()
            .px_4()
            .gap_2()
            .hover(|style| style.bg(rgb(0x2e3035)))
            .when(selected, |this| this.bg(rgb(0x2e3035)))
            .on_click(cx.listener(
                move |this, _: &gpui::ClickEvent, _window, _cx| {
                    this.selected_message = Some(message_id.clone());
                    this.editing = None;
                },
            ));

        if compact {
            row = row.py_0p5().child(
                div()
                    .w(px(56.))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(message.short_time().get(..5).unwrap_or("").to_string()),
            );
        } else {
            let avatar = div()
                .size(px(38.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .overflow_hidden()
                .bg(rgb(color))
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xffffff));
            let avatar = match message.author.avatar_url(64) {
                Some(url) => avatar.child(img(url).size(px(38.))),
                None => avatar.child(message.author.initials()),
            };
            row = row.pt_2().pb_1().child(avatar);
        }

        let mut body = div().flex().flex_col().flex_1().gap_1();
        if !compact {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(color))
                            .child(message.author.display_name().to_string()),
                    )
                    .when(message.author.bot, |this| {
                        this.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(rgb(ACCENT))
                                .text_xs()
                                .text_color(rgb(0xffffff))
                                .child("bot"),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(message.short_time()),
                    )
                    .when(message.pinned, |this| {
                        this.child(div().text_xs().text_color(rgb(MUTED)).child("pinned"))
                    }),
            );
        }

        body = body.child(column);
        row.child(body).into_any_element()
    }

    fn render_embed(&self, embed: &Embed, names: &Names, window: &Window) -> AnyElement {
        let mut text_style = window.text_style();
        text_style.color = rgb(TEXT).into();
        text_style.font_weight = FontWeight::NORMAL;

        let mut body = div().flex().flex_col().flex_1().gap_1();

        if let Some(author) = embed.author.as_ref().filter(|author| !author.name.is_empty()) {
            body = body.child(div().text_xs().text_color(rgb(MUTED)).child(author.name.clone()));
        }
        if let Some(title) = embed.title.as_ref().filter(|title| !title.is_empty()) {
            body = body.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(LINK))
                    .child(title.clone()),
            );
        }
        if let Some(description) = embed
            .description
            .as_ref()
            .filter(|description| !description.is_empty())
        {
            let (text, highlights) = format::render(description, names);
            body = body.child(
                div()
                    .text_sm()
                    .child(StyledText::new(text).with_default_highlights(&text_style, highlights)),
            );
        }
        for field in &embed.fields {
            let (text, highlights) = format::render(&field.value, names);
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(field.name.clone()),
                    )
                    .child(
                        div().text_sm().child(
                            StyledText::new(text).with_default_highlights(&text_style, highlights),
                        ),
                    ),
            );
        }
        if let Some(image) = embed
            .image
            .as_ref()
            .or(embed.thumbnail.as_ref())
            .filter(|media| !media.url.is_empty())
        {
            let size = match (image.width, image.height) {
                (Some(width), Some(height)) => format!("  ·  {width}x{height}"),
                _ => String::new(),
            };
            body = body.child(
                div()
                    .max_w(px(360.))
                    .rounded_sm()
                    .overflow_hidden()
                    .child(
                        img(image.url.clone())
                            .max_w(px(360.))
                            .max_h(px(280.)),
                    ),
            );
            body = body.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("{}{size}", image.url)),
            );
        }
        if let Some(footer) = embed.footer.as_ref().filter(|footer| !footer.text.is_empty()) {
            body = body.child(div().text_xs().text_color(rgb(MUTED)).child(footer.text.clone()));
        }

        div()
            .flex()
            .flex_row()
            .w_full()
            .gap_2()
            .p_2()
            .rounded_sm()
            .bg(rgb(BG_EMBED))
            .child(div().w(px(3.)).bg(rgb(embed.accent())))
            .child(body)
            .into_any_element()
    }

    fn render_action_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self.selected_message()?.clone();
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .text_xs()
            .text_color(rgb(MUTED));

        bar = bar.child(
            div()
                .flex_1()
                .child(format!(
                    "selected: {} — {}",
                    message.author.display_name(),
                    preview(
                        if message.content.trim().is_empty() {
                            "[attachment]"
                        } else {
                            &message.content
                        },
                        60
                    )
                )),
        );

        let reply = message.clone();
        bar = bar.child(
            div()
                .id("action-reply")
                .cursor_pointer()
                .hover(|style| style.text_color(rgb(TEXT)))
                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                    this.reply_to(&reply);
                }))
                .child("reply"),
        );

        if self.is_own(&message) {
            let edit = message.clone();
            bar = bar.child(
                div()
                    .id("action-edit")
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(TEXT)))
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                        this.start_edit(&edit);
                    }))
                    .child("edit"),
            );
            let delete = message.clone();
            bar = bar.child(
                div()
                    .id("action-delete")
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(DANGER)))
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                        this.delete_message(&delete);
                    }))
                    .child("delete"),
            );
        }

        let react = message.clone();
        bar = bar.child(
            div()
                .id("action-react")
                .cursor_pointer()
                .hover(|style| style.text_color(rgb(TEXT)))
                .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, _cx| {
                    this.add_default_reaction(&react);
                }))
                .child("+ 👍"),
        );

        bar = bar.child(
            div()
                .id("action-close")
                .cursor_pointer()
                .hover(|style| style.text_color(rgb(TEXT)))
                .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, _cx| {
                    this.selected_message = None;
                }))
                .child("x"),
        );

        Some(bar.into_any_element())
    }

    fn render_channel_header(
        &self,
        title: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_4()
            .h(px(48.))
            .border_b_1()
            .border_color(rgb(BG_RAIL))
            .text_color(rgb(TEXT))
            .text_sm()
            .font_weight(FontWeight::BOLD)
            .child(div().flex_1().child(title))
            .child(
                div()
                    .id("search-toggle")
                    .text_xs()
                    .text_color(if self.search_open {
                        rgb(ACCENT)
                    } else {
                        rgb(MUTED)
                    })
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(TEXT)))
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, cx| {
                        this.toggle_search();
                        cx.notify();
                    }))
                    .child("search"),
            )
            .into_any_element()
    }

    fn render_search_results(
        &self,
        query: &str,
        results: &[Message],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        if results.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("no results")
                    .into_any_element(),
            );
        }
        for (index, message) in results.iter().enumerate() {
            let channel_id = message.channel_id.clone();
            let channel_name = self
                .channels
                .iter()
                .chain(self.dms.iter())
                .find(|channel| channel.id == channel_id)
                .map(Channel::display_name)
                .unwrap_or_else(|| "channel".to_string());
            let body = preview(&message.content, 140);
            rows.push(
                div()
                    .id(SharedString::from(format!("search-{index}")))
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap_1()
                    .px_4()
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x2e3035)))
                    .on_click(cx.listener(
                        move |this, _: &gpui::ClickEvent, _window, cx| {
                            this.search_open = false;
                            this.search_results = None;
                            this.select_channel(channel_id.clone());
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(author_color(&message.author.id)))
                                    .child(message.author.display_name().to_string()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .child(format!("# {channel_name}")),
                            )
                            .child(div().text_color(rgb(MUTED)).child(message.short_time())),
                    )
                    .child(div().text_sm().text_color(rgb(TEXT)).child(body))
                    .into_any_element(),
            );
        }

        div()
            .id("search-results")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .py_2()
            .child(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("{} results for \"{query}\"", results.len())),
            )
            .children(rows)
            .into_any_element()
    }

    fn render_friends_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let incoming: Vec<&Relationship> =
            self.friends.iter().filter(|friend| friend.is_incoming()).collect();
        let outgoing: Vec<&Relationship> =
            self.friends.iter().filter(|friend| friend.is_outgoing()).collect();
        let friends: Vec<&Relationship> = self
            .friends
            .iter()
            .filter(|friend| friend.is_friend())
            .collect();

        let mut rows: Vec<AnyElement> = Vec::new();

        rows.push(
            div()
                .px_4()
                .pt_3()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(BG_INPUT))
                        .track_focus(&self.friend_focus)
                        .on_key_down(cx.listener(Self::on_friend_key))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &gpui::MouseDownEvent, window, _cx| {
                                window.focus(&this.friend_focus);
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(if self.friend_input.is_empty() {
                                    rgb(MUTED)
                                } else {
                                    rgb(TEXT)
                                })
                                .child(if self.friend_input.is_empty() {
                                    "add friend by username or id".to_string()
                                } else {
                                    format!("{}|", self.friend_input)
                                }),
                        )
                        .child(
                            div()
                                .id("add-friend")
                                .px_3()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(ACCENT))
                                .text_xs()
                                .text_color(rgb(0xffffff))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(0x4752c4)))
                                .on_click(cx.listener(
                                    |this, _: &gpui::ClickEvent, _window, cx| {
                                        this.submit_friend_request();
                                        cx.notify();
                                    },
                                ))
                                .child("send request"),
                        ),
                )
                .into_any_element(),
        );

        if !incoming.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(MUTED))
                    .child(format!("incoming requests — {}", incoming.len()))
                    .into_any_element(),
            );
            for relationship in incoming {
                let user_id = relationship.user.id.clone();
                let accept_id = user_id.clone();
                let ignore_id = user_id.clone();
                let avatar = div()
                    .size(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .overflow_hidden()
                    .bg(rgb(author_color(&relationship.user.id)))
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xffffff));
                let avatar = match relationship.user.avatar_url(64) {
                    Some(url) => avatar.child(img(url).size(px(32.))),
                    None => avatar.child(relationship.user.initials()),
                };
                rows.push(
                    div()
                        .id(SharedString::from(format!("request-{user_id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .child(avatar)
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .child(relationship.user.display_name().to_string()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("accept-{user_id}")))
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(ACCENT))
                                .text_xs()
                                .text_color(rgb(0xffffff))
                                .cursor_pointer()
                                .on_click(cx.listener(
                                    move |this, _: &gpui::ClickEvent, _window, _cx| {
                                        this.send_command(Command::AcceptFriend(
                                            accept_id.clone(),
                                        ));
                                    },
                                ))
                                .child("accept"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("ignore-{user_id}")))
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .cursor_pointer()
                                .hover(|style| style.text_color(rgb(DANGER)))
                                .on_click(cx.listener(
                                    move |this, _: &gpui::ClickEvent, _window, _cx| {
                                        this.send_command(Command::RemoveFriend(
                                            ignore_id.clone(),
                                        ));
                                    },
                                ))
                                .child("ignore"),
                        )
                        .into_any_element(),
                );
            }
        }

        if !outgoing.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(MUTED))
                    .child(format!("outgoing requests — {}", outgoing.len()))
                    .into_any_element(),
            );
            for relationship in outgoing {
                let user_id = relationship.user.id.clone();
                let cancel_id = user_id.clone();
                rows.push(
                    div()
                        .id(SharedString::from(format!("outgoing-{user_id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .child(relationship.user.display_name().to_string()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("cancel-{user_id}")))
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .cursor_pointer()
                                .hover(|style| style.text_color(rgb(DANGER)))
                                .on_click(cx.listener(
                                    move |this, _: &gpui::ClickEvent, _window, _cx| {
                                        this.send_command(Command::RemoveFriend(
                                            cancel_id.clone(),
                                        ));
                                    },
                                ))
                                .child("cancel"),
                        )
                        .into_any_element(),
                );
            }
        }

        rows.push(
            div()
                .px_4()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(MUTED))
                .child(format!("friends — {}", friends.len()))
                .into_any_element(),
        );
        if friends.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("no friends yet")
                    .into_any_element(),
            );
        }
        for relationship in friends {
            let user_id = relationship.user.id.clone();
            let avatar = div()
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .overflow_hidden()
                .bg(rgb(author_color(&relationship.user.id)))
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xffffff));
            let avatar = match relationship.user.avatar_url(64) {
                Some(url) => avatar.child(img(url).size(px(32.))),
                None => avatar.child(relationship.user.initials()),
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("friend-{user_id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x2e3035)))
                    .on_click(cx.listener(
                        move |this, _: &gpui::ClickEvent, _window, cx| {
                            this.send_command(Command::OpenDm(user_id.clone()));
                            cx.notify();
                        },
                    ))
                    .child(avatar)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .child(relationship.user.display_name().to_string()),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child("message"))
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .h(px(48.))
                    .border_b_1()
                    .border_color(rgb(BG_RAIL))
                    .text_color(rgb(TEXT))
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child("friends"),
            )
            .child(
                div()
                    .id("friends-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_forum_posts(&self, channel_id: &str, cx: &mut Context<Self>) -> AnyElement {
        let posts = self
            .forum_threads
            .get(channel_id)
            .cloned()
            .unwrap_or_default();
        let mut rows: Vec<AnyElement> = Vec::new();
        if posts.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("no posts loaded. creating posts isn't supported yet.")
                    .into_any_element(),
            );
        }
        for (index, post) in posts.into_iter().enumerate() {
            let thread_id = post.id.clone();
            let thread = post.clone();
            let name = post.display_name();
            let select_id = thread_id.clone();
            rows.push(
                div()
                    .id(SharedString::from(format!("post-{index}")))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_4()
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x2e3035)))
                    .on_click(cx.listener(
                        move |this, _: &gpui::ClickEvent, _window, cx| {
                            if let Some(guild_id) = this.selected_guild.clone() {
                                let list = this.threads.entry(guild_id).or_default();
                                if !list.iter().any(|item| item.id == thread_id) {
                                    list.push(thread.clone());
                                }
                            }
                            this.select_channel(select_id.clone());
                            cx.notify();
                        },
                    ))
                    .child(div().text_sm().font_weight(FontWeight::BOLD).child(name))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("forum post"),
                    )
                    .into_any_element(),
            );
        }

        div()
            .id("forum-posts")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .py_2()
            .children(rows)
            .into_any_element()
    }

    fn render_members(&self) -> impl IntoElement {
        let guild_id = self.selected_guild.clone().unwrap_or_default();
        let mut entries: Vec<(String, String, Option<u32>)> = self
            .members
            .get(&guild_id)
            .map(|roster| {
                roster
                    .values()
                    .map(|entry| {
                        (
                            entry.name.clone(),
                            entry.status.clone(),
                            self.member_color(Some(&guild_id), &entry.user_id),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        entries.sort_by(|a, b| {
            status_rank(&a.1)
                .cmp(&status_rank(&b.1))
                .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
        });
        let online = entries.iter().filter(|(_, status, _)| status != "offline").count();
        let total = entries.len();
        let header = if total == 0 {
            "members".to_string()
        } else {
            format!("members — {online}/{total}")
        };

        let mut roster: Vec<AnyElement> = Vec::new();
        if total == 0 {
            roster.push(
                div()
                    .px_1()
                    .py_1()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("no members loaded")
                    .into_any_element(),
            );
        }
        for (index, (name, status, color)) in entries.into_iter().enumerate() {
            roster.push(
                div()
                    .id(SharedString::from(format!("member-{index}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .py_1()
                    .child(div().size(px(8.)).rounded_full().bg(rgb(status_color(&status))))
                    .child(
                        div()
                            .text_sm()
                            .text_color(match color {
                                Some(color) => rgb(color),
                                None if status == "offline" => rgb(MUTED),
                                None => rgb(TEXT),
                            })
                            .child(name),
                    )
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .w(px(200.))
            .h_full()
            .bg(rgb(BG_SIDEBAR))
            .child(
                div()
                    .px_3()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BG_RAIL))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(MUTED))
                    .child(header),
            )
            .child(
                div()
                    .id("members")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .p_2()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(roster),
            )
    }

    fn render_messages(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(error) = self.error.as_ref() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    div()
                        .text_color(rgb(DANGER))
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .child("something went wrong"),
                )
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .text_sm()
                        .text_center()
                        .child(error.clone()),
                )
                .into_any_element();
        }

        if self.friends_view {
            return self.render_friends_page(cx).into_any_element();
        }

        if let Some(channel) = self.current_channel() {
            if channel.is_forum() && !self.search_open {
                let channel_id = channel.id.clone();
                let channel_name = channel.display_name();
                return div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .child(self.render_channel_header(channel_name, cx))
                    .child(self.render_forum_posts(&channel_id, cx))
                    .child(self.render_composer(window, cx))
                    .into_any_element();
            }
        }

        let Some(channel_name) = self.current_channel_name() else {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(rgb(MUTED))
                .text_sm()
                .child(if self.loading {
                    "loading servers..."
                } else {
                    "pick a channel on the left"
                })
                .into_any_element();
        };

        if self.search_open {
            if let Some((query, results)) = self.search_results.as_ref() {
                return div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .child(self.render_channel_header(channel_name, cx))
                    .child(self.render_search_results(query, results, cx))
                    .child(self.render_composer(window, cx))
                    .into_any_element();
            }
        }

        let channel_id = self.selected_channel.clone().unwrap_or_default();
        let names = self.names_for(&channel_id);
        let typed_message: &[Message] = self
            .messages
            .get(&channel_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut rows: Vec<AnyElement> = Vec::new();

        if !typed_message.is_empty() {
            rows.push(
                div()
                    .id("load-older")
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(TEXT)))
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, _cx| {
                        this.load_older();
                    }))
                    .child("load older messages")
                    .into_any_element(),
            );
        }

        let mut previous: Option<&Message> = None;
        let mut last_day = "";
        for message in typed_message {
            let same_day = message.day() == last_day;
            if !same_day {
                last_day = message.day();
                rows.push(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .child(
                            div()
                                .flex_1()
                                .h(px(1.))
                                .bg(rgb(BG_RAIL)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(MUTED))
                                .child(message.day().to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h(px(1.))
                                .bg(rgb(BG_RAIL)),
                        )
                        .into_any_element(),
                );
            }

            let compact = same_day
                && previous
                    .map(|previous| {
                        previous.author.id == message.author.id
                            && previous.referenced_message.is_none()
                            && message.referenced_message.is_none()
                            && previous
                                .minutes()
                                .zip(message.minutes())
                                .map(|(before, after)| after - before < 5)
                                .unwrap_or(false)
                    })
                    .unwrap_or(false);

            rows.push(self.render_message(message, compact, &names, window, cx));
            previous = Some(message);
        }

        let typing = self
            .typing
            .get(&channel_id)
            .filter(|(_, at)| at.elapsed() < TYPING_TIMEOUT)
            .map(|(name, _)| format!("{name} is typing…"))
            .unwrap_or_default();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .child(self.render_channel_header(channel_name, cx))
            .when_some(self.render_toast(cx), |this, toast| this.child(toast))
            .child(
                div()
                    .id("messages")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.messages_scroll)
                    .py_2()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px_3()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(typing),
                    )
                    .when_some(self.render_action_bar(cx), |this, bar| this.child(bar))
                    .child(self.render_composer(window, cx)),
            )
            .into_any_element()
    }

    fn open_browser(&mut self) {
        let dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| PathBuf::from("."));
        self.load_dir(dir);
    }

    fn load_dir(&mut self, dir: PathBuf) {
        let mut entries: Vec<(PathBuf, bool)> = Vec::new();
        let mut error = None;
        match std::fs::read_dir(&dir) {
            Ok(read) => {
                for entry in read.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    let is_dir = path.is_dir();
                    entries.push((path, is_dir));
                    if entries.len() >= 400 {
                        break;
                    }
                }
                entries.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| a.0.file_name().cmp(&b.0.file_name()))
                });
            }
            Err(err) => error = Some(err.to_string()),
        }
        self.browser = Some(FileBrowser {
            dir,
            entries,
            error,
        });
    }

    fn render_browser(&self, browser: &FileBrowser, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(error) = browser.error.as_ref() {
            rows.push(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(rgb(DANGER))
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        for (index, (path, is_dir)) in browser.entries.iter().enumerate() {
            let path = path.clone();
            let is_dir = *is_dir;
            let label = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            rows.push(
                div()
                    .id(SharedString::from(format!("browse-{index}")))
                    .flex()
                    .flex_row()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(BG_HOVER)))
                    .on_click(cx.listener(
                        move |this, _: &gpui::ClickEvent, _window, cx| {
                            if is_dir {
                                this.load_dir(path.clone());
                            } else if let Some(channel_id) = this.selected_channel.clone() {
                                this.send_command(Command::UploadFile {
                                    channel_id,
                                    path: path.to_string_lossy().to_string(),
                                });
                                this.browser = None;
                            }
                            cx.notify();
                        },
                    ))
                    .child(div().w(px(28.)).text_color(rgb(MUTED)).child(if is_dir {
                        "dir"
                    } else {
                        "file"
                    }))
                    .child(div().flex_1().text_color(rgb(TEXT)).child(label))
                    .into_any_element(),
            );
        }

        let parent = browser.dir.parent().map(|parent| parent.to_path_buf());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .mb_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(BG_RAIL))
            .bg(rgb(BG_SIDEBAR))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(
                        div()
                            .id("browse-up")
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgb(TEXT)))
                            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, cx| {
                                if let Some(parent) = parent.clone() {
                                    this.load_dir(parent);
                                    cx.notify();
                                }
                            }))
                            .child("up"),
                    )
                    .child(
                        div()
                            .id("browse-close")
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgb(DANGER)))
                            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _window, cx| {
                                this.browser = None;
                                cx.notify();
                            }))
                            .child("close"),
                    )
                    .child(div().flex_1().child(browser.dir.display().to_string())),
            )
            .child(
                div()
                    .id("browse-entries")
                    .flex()
                    .flex_col()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_rich_content(
        &self,
        text: &str,
        highlights: &[(std::ops::Range<usize>, HighlightStyle)],
        text_style: &TextStyle,
    ) -> AnyElement {
        let mut children: Vec<AnyElement> = Vec::new();
        let mut offset = 0usize;
        for token in text.split_inclusive([' ', '\n']) {
            let start = offset;
            offset += token.len();
            let newlines = token.chars().rev().take_while(|c| *c == '\n').count();
            let piece = &token[..token.len() - newlines];
            if !piece.is_empty() {
                if let Some((_name, id)) = format::custom_emoji(piece.trim()) {
                    children.push(
                        img(format!(
                            "https://cdn.discordapp.com/emojis/{id}.png?size=48"
                        ))
                        .size(px(20.))
                        .into_any_element(),
                    );
                } else {
                    let clipped = format::clip_highlights(highlights, start..start + piece.len());
                    children.push(
                        StyledText::new(piece.to_string())
                            .with_default_highlights(text_style, clipped)
                            .into_any_element(),
                    );
                }
            }
            for _ in 0..newlines {
                children.push(div().w_full().h(px(0.)).into_any_element());
            }
        }
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .children(children)
            .into_any_element()
    }

    fn render_emoji_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        const EMOJI: [&str; 24] = [
            "👍", "👎", "❤️", "😂", "😮", "😢", "😡", "🎉", "🔥", "✅", "❌", "👀", "🙏", "💀",
            "🤔", "😎", "🤝", "👌", "💯", "🚀", "☕", "🍕", "🐱", "✨",
        ];
        let target = self.selected_message().map(|message| message.id.clone());
        let mut buttons: Vec<AnyElement> = Vec::new();
        for (index, emoji) in EMOJI.iter().enumerate() {
            let emoji = emoji.to_string();
            let label = emoji.clone();
            let target = target.clone();
            buttons.push(
                div()
                    .id(SharedString::from(format!("emoji-{index}")))
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(BG_HOVER)))
                    .on_click(cx.listener(
                        move |this, _: &gpui::ClickEvent, _window, cx| {
                            match target.as_ref() {
                                Some(message_id) => this.add_reaction(message_id, &emoji),
                                None => this.insert_input(&emoji),
                            }
                            cx.notify();
                        },
                    ))
                    .child(label)
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_1()
            .pt_1()
            .children(buttons)
            .into_any_element()
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, body, channel_id, at) = self.toast.as_ref()?;
        if at.elapsed() > Duration::from_secs(8) {
            return None;
        }
        let title = title.clone();
        let body = body.clone();
        let channel_id = channel_id.clone();
        Some(
            div()
                .id("toast")
                .flex()
                .flex_col()
                .gap_1()
                .mx_4()
                .mb_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(ACCENT))
                .bg(rgb(BG_INPUT))
                .cursor_pointer()
                .on_click(cx.listener(
                    move |this, _: &gpui::ClickEvent, _window, cx| {
                        this.toast = None;
                        this.select_channel(channel_id.clone());
                        cx.notify();
                    },
                ))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(TEXT))
                        .child(title),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(body))
                .into_any_element(),
        )
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.input_focus.is_focused(window);
        let editing = self.editing.is_some();
        let placeholder = if self.attach_open {
            "path to file — enter uploads it, esc cancels".to_string()
        } else if self.search_open {
            self.current_channel_name()
                .map(|name| format!("search {name} — enter runs it, esc closes"))
                .unwrap_or_else(|| "search — enter runs it, esc closes".to_string())
        } else if editing {
            "editing message — enter saves, esc cancels".to_string()
        } else {
            self.current_channel_name()
                .map(|name| format!("message {name}"))
                .unwrap_or_else(|| "pick a channel first".to_string())
        };

        let showing_placeholder = self.input.is_empty() && !focused;
        let mut display = if showing_placeholder {
            placeholder
        } else {
            self.input.clone()
        };
        let caret = if focused { "│" } else { "" };
        let caret_start = self.cursor.min(display.len());
        if !caret.is_empty() {
            display.insert_str(caret_start, caret);
        }
        let mut text_style = window.text_style();
        text_style.color = if showing_placeholder {
            rgb(MUTED).into()
        } else {
            rgb(TEXT).into()
        };
        text_style.font_weight = FontWeight::NORMAL;
        let highlights = if caret.is_empty() {
            Vec::new()
        } else {
            vec![(
                caret_start..caret_start + caret.len(),
                HighlightStyle {
                    color: Some(rgb(ACCENT).into()),
                    ..Default::default()
                },
            )]
        };

        div()
            .p_3()
            .on_drop::<ExternalPaths>(cx.listener(
                |this, paths: &ExternalPaths, _window, _cx| {
                    let Some(channel_id) = this.selected_channel.clone() else {
                        return;
                    };
                    for path in paths.paths().iter().take(5) {
                        this.send_command(Command::UploadFile {
                            channel_id: channel_id.clone(),
                            path: path.to_string_lossy().to_string(),
                        });
                    }
                },
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(BG_INPUT))
                            .track_focus(&self.input_focus)
                            .on_key_down(cx.listener(Self::on_composer_key))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &gpui::MouseDownEvent, window, _cx| {
                                    window.focus(&this.input_focus);
                                    this.cursor = this.input.len();
                                }),
                            )
                            .child(
                                div().flex_1().text_sm().child(
                                    StyledText::new(display)
                                        .with_default_highlights(&text_style, highlights),
                                ),
                            )
                            .child(
                                div()
                                    .id("emoji-toggle")
                                    .pl_2()
                                    .text_xs()
                                    .text_color(if self.emoji_picker {
                                        rgb(ACCENT)
                                    } else {
                                        rgb(MUTED)
                                    })
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgb(TEXT)))
                                    .on_click(cx.listener(
                                        |this, _: &gpui::ClickEvent, _window, cx| {
                                            this.emoji_picker = !this.emoji_picker;
                                            cx.notify();
                                        },
                                    ))
                                    .child("emoji"),
                            )
                            .child(
                                div()
                                    .id("attach-toggle")
                                    .pl_2()
                                    .text_xs()
                                    .text_color(if self.attach_open {
                                        rgb(ACCENT)
                                    } else {
                                        rgb(MUTED)
                                    })
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgb(TEXT)))
                                    .on_click(cx.listener(
                                        |this, _: &gpui::ClickEvent, _window, cx| {
                                            this.attach_open = !this.attach_open;
                                            this.input.clear();
                                            this.cursor = 0;
                                            cx.notify();
                                        },
                                    ))
                                    .child("attach"),
                            )
                            .child(
                                div()
                                    .id("browse-toggle")
                                    .pl_2()
                                    .text_xs()
                                    .text_color(if self.browser.is_some() {
                                        rgb(ACCENT)
                                    } else {
                                        rgb(MUTED)
                                    })
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgb(TEXT)))
                                    .on_click(cx.listener(
                                        |this, _: &gpui::ClickEvent, _window, cx| {
                                            if this.browser.is_some() {
                                                this.browser = None;
                                            } else {
                                                this.open_browser();
                                            }
                                            cx.notify();
                                        },
                                    ))
                                    .child("browse"),
                            ),
                    )
                    .when_some(self.browser.as_ref(), |this, browser| {
                        this.child(self.render_browser(browser, cx))
                    })
                    .when(self.emoji_picker, |this| {
                        this.child(self.render_emoji_picker(cx))
                    })
                    .when_some(self.replying_to.as_ref(), |this, target| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .px_1()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(format!(
                                            "replying to {}: {}",
                                            target.author, target.preview
                                        )),
                                )
                                .child(
                                    div()
                                        .id("cancel-reply")
                                        .cursor_pointer()
                                        .hover(|style| style.text_color(rgb(DANGER)))
                                        .on_click(cx.listener(
                                            |this, _: &gpui::ClickEvent, _window, _cx| {
                                                this.replying_to = None;
                                            },
                                        ))
                                        .child("cancel"),
                                ),
                        )
                    }),
            )
    }
}

impl Render for Rustcord {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.login_open {
            return self.render_login(window, cx).into_any_element();
        }

        let members = self
            .selected_guild
            .is_some()
            .then(|| self.render_members());

        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(rgb(BG_MAIN))
            .text_color(rgb(TEXT))
            .child(self.render_rail(cx))
            .child(self.render_channels(cx))
            .child(self.render_messages(window, cx))
            .when_some(members, |this, members| this.child(members))
            .into_any_element()
    }
}

fn load_token() -> Option<String> {
    if let Ok(token) = std::env::var("DISCORD_TOKEN") {
        let token = token.trim().to_string();
        if !token.is_empty() {
            return Some(token);
        }
    }

    std::fs::read_to_string(token_path()?)
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

/// `%APPDATA%\rustcord\token` on windows, `$XDG_CONFIG_HOME|~/.config/rustcord/token` elsewhere.
fn token_path() -> Option<std::path::PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(std::path::PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))
    }?;
    Some(base.join("rustcord").join("token"))
}

fn main() {
    discord::install_crypto_provider();
    Application::new().run(|cx: &mut App| {
        cx.set_http_client(Arc::new(ReqwestHttpClient::new()));
        let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(SharedString::from("rustcord")),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| Rustcord::new(window, cx)),
        )
        .expect("failed to open window");
        cx.activate(true);
    });
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use std::task::Poll;

    /// the gui only loads images after login, so this checks the http plumbing
    /// by hand. ignored because it needs the network.
    #[test]
    #[ignore = "hits the network"]
    fn http_client_fetches_an_avatar() {
        let client = ReqwestHttpClient::new();
        let request = Request::builder()
            .uri("https://cdn.discordapp.com/embed/avatars/0.png")
            .body(AsyncBody::empty())
            .unwrap();
        let mut future = Box::pin(client.send(request));
        let waker = futures_util::task::noop_waker();
        let mut context = std::task::Context::from_waker(&waker);
        let response = loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(result) => break result.expect("request failed"),
                Poll::Pending => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.headers()["content-type"], "image/png");
    }
}
