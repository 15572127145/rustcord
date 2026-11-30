pub mod api;
pub mod client_props;
pub mod gateway;
pub mod model;

use async_channel::{Receiver, Sender};

use api::Api;
use model::{Channel, Emoji, Guild, GuildFolder, GuildMember, Message, Presence, Relationship, Role, User, VoiceState};

#[derive(Debug, Clone)]
pub enum Command {
    FetchGuilds,
    FetchPrivateChannels,
    FetchChannels(String),
    FetchMessages { channel_id: String, limit: u32 },
    FetchOlderMessages { channel_id: String, before: String, limit: u32 },
    SendMessage { channel_id: String, content: String, reply_to: Option<String> },
    EditMessage { channel_id: String, message_id: String, content: String },
    DeleteMessage { channel_id: String, message_id: String },
    SendTyping(String),
    AckChannel { channel_id: String, message_id: String },
    FetchRelationships,
    FetchUserSettings,
    FetchForumThreads(String),
    UploadFile { channel_id: String, path: String },
    CreateForumPost { channel_id: String, name: String, content: String },
    AcceptFriend(String),
    SendFriendRequest(String),
    RemoveFriend(String),
    OpenDm(String),
    Search {
        guild_id: Option<String>,
        channel_id: Option<String>,
        query: String,
    },
    AddReaction { channel_id: String, message_id: String, emoji: String },
    RemoveReaction { channel_id: String, message_id: String, emoji: String },
}

#[derive(Debug, Clone)]
pub enum Event {
    Ready(User),
    Guilds(Vec<Guild>),
    PrivateChannels(Vec<Channel>),
    Channels { guild_id: String, channels: Vec<Channel> },
    ChannelsChanged { guild_id: String },
    Messages { channel_id: String, messages: Vec<Message> },
    OlderMessages { channel_id: String, messages: Vec<Message> },
    MessageCreated(Message),
    MessageUpdated(Message),
    MessageSent(Message),
    MessageDeleted { channel_id: String, message_id: String },
    MessagesDeleted { channel_id: String, message_ids: Vec<String> },
    ReactionAdded {
        channel_id: String,
        message_id: String,
        emoji: Emoji,
        user_id: Option<String>,
    },
    ReactionRemoved {
        channel_id: String,
        message_id: String,
        emoji: Emoji,
        user_id: Option<String>,
    },
    ReactionsCleared { channel_id: String, message_id: String },
    Typing { channel_id: String, user_id: String },
    /// full voice roster of a guild, from `GUILD_CREATE`
    VoiceStates { guild_id: String, states: Vec<VoiceState> },
    VoiceStateUpdated(VoiceState),
    /// initial member list and presence snapshot, from `GUILD_CREATE`
    GuildMembers {
        guild_id: String,
        members: Vec<GuildMember>,
        presences: Vec<Presence>,
    },
    PresenceUpdated(Presence),
    MemberAdded { guild_id: String, member: GuildMember },
    MemberUpdated { guild_id: String, member: GuildMember },
    MemberRemoved { guild_id: String, user_id: String },
    /// the current channel was read up to `message_id`
    ChannelAcked { channel_id: String },
    Relationships(Vec<Relationship>),
    /// a friend request was accepted or a relationship removed; refetch
    RelationshipsChanged,
    DmOpened(Channel),
    SearchResults { query: String, messages: Vec<Message> },
    Threads { guild_id: String, threads: Vec<Channel> },
    ThreadUpserted { guild_id: String, thread: Channel },
    ThreadRemoved { guild_id: String, thread_id: String },
    GuildRoles { guild_id: String, roles: Vec<Role> },
    GuildFolders(Vec<GuildFolder>),
    ForumThreads { channel_id: String, threads: Vec<Channel> },
    ForumPostCreated(Channel),
    Error(String),
    LoginFailed(String),
    Status(String),
}

/// Installs the rustls crypto provider used by both reqwest and the gateway.
/// Safe to call more than once.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Spawns a background thread that owns the tokio runtime, the REST client and
/// the gateway connection. UI code talks to it through the command channel and
/// receives results through the event channel.
pub fn spawn_worker(token: String, commands: Receiver<Command>, events: Sender<Event>) {
    install_crypto_provider();
    std::thread::Builder::new()
        .name("discord-worker".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = events.send_blocking(Event::Error(format!(
                        "failed to start tokio runtime: {err}"
                    )));
                    return;
                }
            };

            runtime.block_on(async move {
                let api = Api::new(token.clone());

                let gateway_events = events.clone();
                tokio::spawn(async move {
                    gateway::run(token, gateway_events).await;
                });

                match api.current_user().await {
                    Ok(user) => {
                        let _ = events.send(Event::Ready(user)).await;
                    }
                    Err(err) => {
                        let _ = events
                            .send(Event::LoginFailed(format!("login failed: {err}")))
                            .await;
                    }
                }

                while let Ok(command) = commands.recv().await {
                    let api = api.clone();
                    let events = events.clone();
                    tokio::spawn(async move {
                        handle_command(api, command, events).await;
                    });
                }
            });
        })
        .expect("failed to spawn discord worker thread");
}

async fn handle_command(api: Api, command: Command, events: Sender<Event>) {
    let result: anyhow::Result<Option<Event>> = match command {
        Command::FetchGuilds => api.guilds().await.map(|guilds| Some(Event::Guilds(guilds))),
        Command::FetchPrivateChannels => api
            .private_channels()
            .await
            .map(|channels| Some(Event::PrivateChannels(channels))),
        Command::FetchChannels(guild_id) => api
            .guild_channels(&guild_id)
            .await
            .map(|channels| Some(Event::Channels { guild_id, channels })),
        Command::FetchMessages { channel_id, limit } => {
            api.messages(&channel_id, limit)
                .await
                .map(|messages| {
                    Some(Event::Messages {
                        channel_id,
                        messages,
                    })
                })
        }
        Command::FetchOlderMessages {
            channel_id,
            before,
            limit,
        } => api
            .messages_before(&channel_id, &before, limit)
            .await
            .map(|messages| {
                Some(Event::OlderMessages {
                    channel_id,
                    messages,
                })
            }),
        Command::SendMessage {
            channel_id,
            content,
            reply_to,
        } => api
            .send_message(&channel_id, &content, reply_to.as_deref())
            .await
            .map(|message| Some(Event::MessageSent(message))),
        Command::EditMessage {
            channel_id,
            message_id,
            content,
        } => api
            .edit_message(&channel_id, &message_id, &content)
            .await
            .map(|message| Some(Event::MessageUpdated(message))),
        Command::DeleteMessage {
            channel_id,
            message_id,
        } => api
            .delete_message(&channel_id, &message_id)
            .await
            .map(|()| {
                Some(Event::MessageDeleted {
                    channel_id,
                    message_id,
                })
            }),
        Command::SendTyping(channel_id) => api.send_typing(&channel_id).await.map(|()| None),
        Command::AckChannel {
            channel_id,
            message_id,
        } => api
            .ack_message(&channel_id, &message_id)
            .await
            .map(|()| Some(Event::ChannelAcked { channel_id })),
        Command::FetchUserSettings => api.user_settings().await.map(|folders| {
            Some(Event::GuildFolders(
                folders
                    .into_iter()
                    .filter_map(|folder| serde_json::from_value::<GuildFolder>(folder).ok())
                    .collect(),
            ))
        }),
        Command::CreateForumPost {
            channel_id,
            name,
            content,
        } => api
            .create_forum_post(&channel_id, &name, &content)
            .await
            .map(|thread| Some(Event::ForumPostCreated(thread))),
        Command::UploadFile { channel_id, path } => api
            .upload_file(&channel_id, &path)
            .await
            .map(|message| Some(Event::MessageSent(message))),
        Command::FetchForumThreads(channel_id) => api
            .forum_threads(&channel_id)
            .await
            .map(|threads| Some(Event::ForumThreads { channel_id, threads })),
        Command::FetchRelationships => api
            .relationships()
            .await
            .map(|relationships| Some(Event::Relationships(relationships))),
        Command::AcceptFriend(user_id) => api
            .accept_friend(&user_id)
            .await
            .map(|()| Some(Event::RelationshipsChanged)),
        Command::SendFriendRequest(target) => api
            .send_friend_request(&target)
            .await
            .map(|()| Some(Event::RelationshipsChanged)),
        Command::RemoveFriend(user_id) => api
            .remove_relationship(&user_id)
            .await
            .map(|()| Some(Event::RelationshipsChanged)),
        Command::OpenDm(user_id) => api
            .open_dm(&user_id)
            .await
            .map(|channel| Some(Event::DmOpened(channel))),
        Command::Search {
            guild_id,
            channel_id,
            query,
        } => {
            let result = match (guild_id, channel_id) {
                (Some(guild_id), _) => api.search_guild(&guild_id, &query).await,
                (None, Some(channel_id)) => api.search_channel(&channel_id, &query).await,
                (None, None) => Ok(Vec::new()),
            };
            result.map(|messages| {
                Some(Event::SearchResults {
                    query,
                    messages,
                })
            })
        }
        Command::AddReaction {
            channel_id,
            message_id,
            emoji,
        } => api
            .add_reaction(&channel_id, &message_id, &emoji)
            .await
            .map(|()| None),
        Command::RemoveReaction {
            channel_id,
            message_id,
            emoji,
        } => api
            .remove_reaction(&channel_id, &message_id, &emoji)
            .await
            .map(|()| None),
    };

    match result {
        Ok(Some(event)) => {
            let _ = events.send(event).await;
        }
        Ok(None) => {}
        Err(err) => {
            let _ = events.send(Event::Error(err.to_string())).await;
        }
    }
}
