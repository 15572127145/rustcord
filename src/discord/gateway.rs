use std::time::Duration;

use anyhow::{Context as _, Result};
use async_channel::Sender;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};

use super::Event;
use super::model::{Channel, Emoji, GuildMember, Message, Presence, Role, User, VoiceState};

const GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
const MAX_BACKOFF_SECS: u64 = 30;

/// A resumable gateway session. keeping the id lets a reconnect replay the
/// events missed while the socket was down instead of re-identifying and
/// refetching everything.
#[derive(Debug, Default)]
struct Session {
    id: String,
    resume_url: Option<String>,
}

/// Keeps a gateway connection alive forever, resuming the session when it can
/// and forwarding dispatch events to the UI.
pub async fn run(token: String, events: Sender<Event>) {
    let mut session: Option<Session> = None;
    let mut sequence: Option<i64> = None;
    let mut backoff = 1u64;
    // consecutive failed identifies with no session; discord rate-limits (and
    // eventually flags) accounts that reconnect-loop, so back off instead.
    let mut failed_identifies = 0u32;

    loop {
        let mut immediate = false;
        let result = connect_and_run(
            &token,
            &events,
            &mut session,
            &mut sequence,
            &mut backoff,
            &mut immediate,
            &mut failed_identifies,
        )
        .await;

        if let Err(err) = result {
            let message = format!("{err:#}");
            // a rejected token cannot be retried away, and an identify
            // storm is what gets accounts terminated.
            if message.contains("authentication failed") {
                let _ = events.send(Event::LoginFailed(message)).await;
                return;
            }
            let _ = events
                .send(Event::Status(format!("gateway: {message}")))
                .await;
        }

        if immediate {
            tokio::time::sleep(Duration::from_millis(500)).await;
        } else {
            let factor = 1u64 << failed_identifies.min(4);
            let wait = backoff.saturating_mul(factor).min(MAX_BACKOFF_SECS);
            tokio::time::sleep(Duration::from_secs(wait)).await;
            backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
            failed_identifies = failed_identifies.saturating_add(1);
        }
    }
}

async fn connect_and_run(
    token: &str,
    events: &Sender<Event>,
    session: &mut Option<Session>,
    sequence: &mut Option<i64>,
    backoff: &mut u64,
    immediate: &mut bool,
    failed_identifies: &mut u32,
) -> Result<()> {
    let url = session
        .as_ref()
        .and_then(|session| session.resume_url.as_deref())
        .map(|base| format!("{}/?v=10&encoding=json", base.trim_end_matches('/')))
        .unwrap_or_else(|| GATEWAY_URL.to_string());

    let (mut socket, _) = connect_async(&url)
        .await
        .context("could not reach the discord gateway")?;

    let mut heartbeat_interval: Option<Duration> = None;
    let mut next_heartbeat: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            incoming = socket.next() => {
                let Some(incoming) = incoming else {
                    return Ok(());
                };
                let text = match incoming.context("gateway read error")? {
                    WsMessage::Text(text) => text,
                    WsMessage::Ping(payload) => {
                        socket.send(WsMessage::Pong(payload)).await.ok();
                        continue;
                    }
                    WsMessage::Close(frame) => {
                        // 4004 means discord rejected the token; anything else
                        // is worth a logged code before we retry.
                        if let Some(frame) = frame {
                            let code = u16::from(frame.code);
                            if code == 4004 {
                                anyhow::bail!("authentication failed ({code})");
                            }
                            return Err(anyhow::anyhow!(
                                "gateway closed with {code}: {}",
                                frame.reason
                            ));
                        }
                        return Ok(());
                    }
                    _ => continue,
                };

                let payload: Value = serde_json::from_str(text.as_str())
                    .context("invalid gateway payload")?;
                if let Some(s) = payload.get("s").and_then(Value::as_i64) {
                    *sequence = Some(s);
                }

                match payload.get("op").and_then(Value::as_u64) {
                    Some(10) => {
                        let interval_ms = payload["d"]["heartbeat_interval"]
                            .as_u64()
                            .unwrap_or(41_250);
                        let interval = Duration::from_millis(interval_ms);
                        heartbeat_interval = Some(interval);
                        next_heartbeat = Some(tokio::time::Instant::now() + interval);

                        if let Some(existing) = session.as_ref() {
                            let resume = json!({
                                "op": 6,
                                "d": {
                                    "token": token,
                                    "session_id": existing.id,
                                    "seq": sequence.unwrap_or(0),
                                }
                            });
                            socket
                                .send(WsMessage::text(resume.to_string()))
                                .await
                                .context("failed to send resume")?;
                        } else {
                            socket
                                .send(WsMessage::text(identify_payload(token).to_string()))
                                .await
                                .context("failed to send identify")?;
                        }
                    }
                    Some(11) => {}
                    Some(1) => {
                        send_heartbeat(&mut socket, *sequence).await?;
                        if let Some(interval) = heartbeat_interval {
                            next_heartbeat = Some(tokio::time::Instant::now() + interval);
                        }
                    }
                    Some(7) => {
                        *immediate = true;
                        return Ok(());
                    }
                    Some(9) => {
                        // false means the session is gone, true means try resuming again
                        let resumable = payload["d"].as_bool().unwrap_or(false);
                        if !resumable {
                            *session = None;
                            *sequence = None;
                        }
                        // re-identify through the normal backoff path, never
                        // the fast one: an invalid session loop is an
                        // identify storm.
                        *immediate = false;
                        return Ok(());
                    }
                    Some(0) => {
                        let event_name = payload["t"].as_str().unwrap_or_default();
                        let data = &payload["d"];

                        match event_name {
                            "READY" => {
                                if let Some(id) = data["session_id"].as_str() {
                                    *session = Some(Session {
                                        id: id.to_string(),
                                        resume_url: data["resume_gateway_url"]
                                            .as_str()
                                            .map(str::to_string),
                                    });
                                }
                                *backoff = 1;
                                *failed_identifies = 0;
                                if let Ok(user) = serde_json::from_value::<User>(data["user"].clone()) {
                                    let _ = events.send(Event::Ready(user)).await;
                                }
                            }
                            "RESUMED" => {
                                *backoff = 1;
                                *failed_identifies = 0;
                                let _ = events.send(Event::Status("gateway resumed".into())).await;
                            }
                            "MESSAGE_CREATE" => {
                                match serde_json::from_value::<Message>(data.clone()) {
                                    Ok(message) => {
                                        let _ = events.send(Event::MessageCreated(message)).await;
                                    }
                                    Err(err) => {
                                        let _ = events
                                            .send(Event::Status(format!("bad message payload: {err}")))
                                            .await;
                                    }
                                }
                            }
                            "MESSAGE_UPDATE" => {
                                // updates can be partial (embeds only), those are skipped
                                if let Ok(message) = serde_json::from_value::<Message>(data.clone()) {
                                    let _ = events.send(Event::MessageUpdated(message)).await;
                                }
                            }
                            "MESSAGE_DELETE" => {
                                if let (Some(channel_id), Some(message_id)) = (
                                    data["channel_id"].as_str(),
                                    data["id"].as_str(),
                                ) {
                                    let _ = events
                                        .send(Event::MessageDeleted {
                                            channel_id: channel_id.to_string(),
                                            message_id: message_id.to_string(),
                                        })
                                        .await;
                                }
                            }
                            "MESSAGE_DELETE_BULK" => {
                                if let Some(channel_id) = data["channel_id"].as_str() {
                                    let ids = data["ids"]
                                        .as_array()
                                        .map(|ids| {
                                            ids.iter()
                                                .filter_map(|id| id.as_str().map(str::to_string))
                                                .collect::<Vec<_>>()
                                        })
                                        .unwrap_or_default();
                                    let _ = events
                                        .send(Event::MessagesDeleted {
                                            channel_id: channel_id.to_string(),
                                            message_ids: ids,
                                        })
                                        .await;
                                }
                            }
                            "TYPING_START" => {
                                if let (Some(channel_id), Some(user_id)) = (
                                    data["channel_id"].as_str(),
                                    data["user_id"].as_str(),
                                ) {
                                    let _ = events
                                        .send(Event::Typing {
                                            channel_id: channel_id.to_string(),
                                            user_id: user_id.to_string(),
                                        })
                                        .await;
                                }
                            }
                            "MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" => {
                                if let (Some(channel_id), Some(message_id), Ok(emoji)) = (
                                    data["channel_id"].as_str(),
                                    data["message_id"].as_str(),
                                    serde_json::from_value::<Emoji>(data["emoji"].clone()),
                                ) {
                                    let event = if event_name.ends_with("ADD") {
                                        Event::ReactionAdded {
                                            channel_id: channel_id.to_string(),
                                            message_id: message_id.to_string(),
                                            emoji,
                                            user_id: data["user_id"].as_str().map(str::to_string),
                                        }
                                    } else {
                                        Event::ReactionRemoved {
                                            channel_id: channel_id.to_string(),
                                            message_id: message_id.to_string(),
                                            emoji,
                                            user_id: data["user_id"].as_str().map(str::to_string),
                                        }
                                    };
                                    let _ = events.send(event).await;
                                }
                            }
                            "MESSAGE_REACTION_REMOVE_ALL" => {
                                if let (Some(channel_id), Some(message_id)) = (
                                    data["channel_id"].as_str(),
                                    data["message_id"].as_str(),
                                ) {
                                    let _ = events
                                        .send(Event::ReactionsCleared {
                                            channel_id: channel_id.to_string(),
                                            message_id: message_id.to_string(),
                                        })
                                        .await;
                                }
                            }
                            "GUILD_CREATE" => {
                                if let Some(guild_id) = data["id"].as_str() {
                                // this is the only place the initial voice roster arrives
                                if let Some(states) = data["voice_states"].as_array() {
                                    let states: Vec<VoiceState> = states
                                        .iter()
                                        .filter_map(|state| {
                                            serde_json::from_value::<VoiceState>(state.clone()).ok()
                                        })
                                        .collect();
                                    let _ = events
                                        .send(Event::VoiceStates {
                                            guild_id: guild_id.to_string(),
                                            states,
                                        })
                                        .await;
                                }
                                // member list + statuses for the sidebar
                                let members: Vec<GuildMember> = data["members"]
                                    .as_array()
                                    .map(|members| {
                                        members
                                            .iter()
                                            .filter_map(|member| {
                                                serde_json::from_value::<GuildMember>(
                                                    member.clone(),
                                                )
                                                .ok()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let presences: Vec<Presence> = data["presences"]
                                    .as_array()
                                    .map(|presences| {
                                        presences
                                            .iter()
                                            .filter_map(|presence| {
                                                serde_json::from_value::<Presence>(
                                                    presence.clone(),
                                                )
                                                .ok()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let _ = events
                                    .send(Event::GuildMembers {
                                        guild_id: guild_id.to_string(),
                                        members,
                                        presences,
                                    })
                                    .await;
                                // role definitions, for member and author colors
                                let roles: Vec<Role> = data["roles"]
                                    .as_array()
                                    .map(|roles| {
                                        roles
                                            .iter()
                                            .filter_map(|role| {
                                                serde_json::from_value::<Role>(role.clone()).ok()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if !roles.is_empty() {
                                    let _ = events
                                        .send(Event::GuildRoles {
                                            guild_id: guild_id.to_string(),
                                            roles,
                                        })
                                        .await;
                                }
                                // active threads come with the guild, not with /guilds/{id}/channels
                                let threads: Vec<Channel> = data["threads"]
                                    .as_array()
                                    .map(|threads| {
                                        threads
                                            .iter()
                                            .filter_map(|thread| {
                                                serde_json::from_value::<Channel>(
                                                    thread.clone(),
                                                )
                                                .ok()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if !threads.is_empty() {
                                    let _ = events
                                        .send(Event::Threads {
                                            guild_id: guild_id.to_string(),
                                            threads,
                                        })
                                        .await;
                                }
                                }
                            }
                            "PRESENCE_UPDATE" => {
                                if let Ok(presence) =
                                    serde_json::from_value::<Presence>(data.clone())
                                {
                                    let _ = events.send(Event::PresenceUpdated(presence)).await;
                                }
                            }
                            "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
                                if let (Some(guild_id), Ok(member)) = (
                                    data["guild_id"].as_str(),
                                    serde_json::from_value::<GuildMember>(data.clone()),
                                ) {
                                    let event = if event_name.ends_with("ADD") {
                                        Event::MemberAdded {
                                            guild_id: guild_id.to_string(),
                                            member,
                                        }
                                    } else {
                                        Event::MemberUpdated {
                                            guild_id: guild_id.to_string(),
                                            member,
                                        }
                                    };
                                    let _ = events.send(event).await;
                                }
                            }
                            "GUILD_MEMBER_REMOVE" => {
                                if let (Some(guild_id), Some(user_id)) = (
                                    data["guild_id"].as_str(),
                                    data["user"]["id"].as_str(),
                                ) {
                                    let _ = events
                                        .send(Event::MemberRemoved {
                                            guild_id: guild_id.to_string(),
                                            user_id: user_id.to_string(),
                                        })
                                        .await;
                                }
                            }
                            "VOICE_STATE_UPDATE" => {
                                if let Ok(state) =
                                    serde_json::from_value::<VoiceState>(data.clone())
                                {
                                    let _ = events
                                        .send(Event::VoiceStateUpdated(state))
                                        .await;
                                }
                            }
                            "THREAD_CREATE" | "THREAD_UPDATE" => {
                                if let (Some(guild_id), Ok(thread)) = (
                                    data["guild_id"].as_str(),
                                    serde_json::from_value::<Channel>(data.clone()),
                                ) {
                                    let _ = events
                                        .send(Event::ThreadUpserted {
                                            guild_id: guild_id.to_string(),
                                            thread,
                                        })
                                        .await;
                                }
                            }
                            "THREAD_DELETE" => {
                                if let (Some(guild_id), Some(thread_id)) =
                                    (data["guild_id"].as_str(), data["id"].as_str())
                                {
                                    let _ = events
                                        .send(Event::ThreadRemoved {
                                            guild_id: guild_id.to_string(),
                                            thread_id: thread_id.to_string(),
                                        })
                                        .await;
                                }
                            }
                            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "CHANNEL_DELETE" => {
                                if let Some(guild_id) = data["guild_id"].as_str() {
                                    let _ = events
                                        .send(Event::ChannelsChanged {
                                            guild_id: guild_id.to_string(),
                                        })
                                        .await;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(next_heartbeat.unwrap_or_else(tokio::time::Instant::now)),
                if next_heartbeat.is_some() =>
            {
                send_heartbeat(&mut socket, *sequence).await?;
                if let Some(interval) = heartbeat_interval {
                    next_heartbeat = Some(tokio::time::Instant::now() + interval);
                }
            }
        }
    }
}

fn identify_payload(token: &str) -> Value {
    json!({
        "op": 2,
        "d": {
            "token": token,
            "capabilities": 16_381,
            "properties": super::client_props::properties(),
            "presence": {
                "status": "online",
                "since": 0,
                "activities": [],
                "afk": false
            },
            "compress": false
        }
    })
}

async fn send_heartbeat<S>(socket: &mut S, sequence: Option<i64>) -> Result<()>
where
    S: SinkExt<WsMessage> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    let payload = json!({ "op": 1, "d": sequence });
    socket
        .send(WsMessage::text(payload.to_string()))
        .await
        .context("failed to send heartbeat")?;
    Ok(())
}
