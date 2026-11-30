use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::model::{Channel, Guild, Message, Relationship, User};

const API_BASE: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_ATTEMPTS: usize = 3;

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    token: String,
}

impl Api {
    pub fn new(token: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .expect("failed to build http client");
        Self {
            http,
            token: token.into(),
        }
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<String> {
        for attempt in 1..=MAX_ATTEMPTS {
            let mut request = self
                .http
                .request(method.clone(), format!("{API_BASE}{path}"))
                .header(reqwest::header::AUTHORIZATION, &self.token);
            if let Some(body) = body.as_ref() {
                request = request.json(body);
            }

            let response = request.send().await.context("request failed")?;
            let status = response.status();
            let text = response.text().await.unwrap_or_default();

            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value["retry_after"].as_f64())
                    .unwrap_or(1.0);
                if attempt == MAX_ATTEMPTS {
                    bail!("rate limited by discord ({retry_after:.1}s)");
                }
                let wait = Duration::from_secs_f64(retry_after.min(5.0));
                tokio::time::sleep(wait).await;
                continue;
            }

            if !status.is_success() {
                bail!("discord returned {status}: {}", truncate(&text, 300));
            }

            return Ok(text);
        }
        unreachable!("retry loop always returns")
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let text = self.request(method, path, body).await?;
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse response: {}", truncate(&text, 300)))
    }

    async fn send_unit(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<()> {
        self.request(method, path, body).await.map(|_| ())
    }

    pub async fn current_user(&self) -> Result<User> {
        self.send(reqwest::Method::GET, "/users/@me", None).await
    }

    pub async fn guilds(&self) -> Result<Vec<Guild>> {
        self.send(reqwest::Method::GET, "/users/@me/guilds", None)
            .await
    }

    /// Direct message and group DM channels.
    pub async fn private_channels(&self) -> Result<Vec<Channel>> {
        self.send(reqwest::Method::GET, "/users/@me/channels", None)
            .await
    }

    pub async fn guild_channels(&self, guild_id: &str) -> Result<Vec<Channel>> {
        let mut channels: Vec<Channel> = self
            .send(
                reqwest::Method::GET,
                &format!("/guilds/{guild_id}/channels"),
                None,
            )
            .await?;
        channels.sort_by_key(|channel| channel.position.unwrap_or(i64::MAX));
        Ok(channels)
    }

    /// Returns messages in chronological order (oldest first).
    pub async fn messages(&self, channel_id: &str, limit: u32) -> Result<Vec<Message>> {
        self.messages_page(channel_id, limit, None).await
    }

    /// One page of history ending before `before`, oldest first.
    pub async fn messages_before(
        &self,
        channel_id: &str,
        before: &str,
        limit: u32,
    ) -> Result<Vec<Message>> {
        self.messages_page(channel_id, limit, Some(before)).await
    }

    async fn messages_page(
        &self,
        channel_id: &str,
        limit: u32,
        before: Option<&str>,
    ) -> Result<Vec<Message>> {
        let mut query = format!("?limit={limit}");
        if let Some(before) = before {
            query.push_str("&before=");
            query.push_str(&encode_segment(before));
        }
        let mut messages: Vec<Message> = self
            .send(
                reqwest::Method::GET,
                &format!("/channels/{channel_id}/messages{query}"),
                None,
            )
            .await?;
        messages.reverse();
        Ok(messages)
    }

    pub async fn send_message(
        &self,
        channel_id: &str,
        content: &str,
        reply_to: Option<&str>,
    ) -> Result<Message> {
        let mut body = json!({ "content": content, "tts": false });
        if let Some(reply_to) = reply_to {
            body["message_reference"] = json!({
                "message_id": reply_to,
                "channel_id": channel_id,
                "fail_if_not_exists": false,
            });
        }
        self.send(
            reqwest::Method::POST,
            &format!("/channels/{channel_id}/messages"),
            Some(body),
        )
        .await
    }

    pub async fn edit_message(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
    ) -> Result<Message> {
        self.send(
            reqwest::Method::PATCH,
            &format!("/channels/{channel_id}/messages/{message_id}"),
            Some(json!({ "content": content })),
        )
        .await
    }

    pub async fn delete_message(&self, channel_id: &str, message_id: &str) -> Result<()> {
        self.send_unit(
            reqwest::Method::DELETE,
            &format!("/channels/{channel_id}/messages/{message_id}"),
            None,
        )
        .await
    }

    pub async fn relationships(&self) -> Result<Vec<Relationship>> {
        self.send(reqwest::Method::GET, "/users/@me/relationships", None)
            .await
    }

    /// Accepts an incoming friend request.
    pub async fn accept_friend(&self, user_id: &str) -> Result<()> {
        self.send_unit(
            reqwest::Method::PUT,
            &format!("/users/@me/relationships/{user_id}"),
            Some(json!({ "type": 1 })),
        )
        .await
    }

    pub async fn remove_relationship(&self, user_id: &str) -> Result<()> {
        self.send_unit(
            reqwest::Method::DELETE,
            &format!("/users/@me/relationships/{user_id}"),
            None,
        )
        .await
    }

    /// Opens (creating if needed) the dm channel with `user_id`.
    pub async fn open_dm(&self, user_id: &str) -> Result<Channel> {
        self.send(
            reqwest::Method::POST,
            "/users/@me/channels",
            Some(json!({ "recipient_id": user_id })),
        )
        .await
    }

    async fn search(&self, path: &str, query: &str) -> Result<Vec<Message>> {
        let response: serde_json::Value = self
            .send(
                reqwest::Method::GET,
                &format!(
                    "{path}?content={}&limit=25",
                    encode_segment(query)
                ),
                None,
            )
            .await?;
        let mut messages = Vec::new();
        if let Some(groups) = response["messages"].as_array() {
            for group in groups {
                if let Some(group) = group.as_array() {
                    for message in group {
                        if let Ok(message) =
                            serde_json::from_value::<Message>(message.clone())
                        {
                            messages.push(message);
                        }
                    }
                }
            }
        }
        Ok(messages)
    }

    pub async fn search_guild(&self, guild_id: &str, query: &str) -> Result<Vec<Message>> {
        self.search(&format!("/guilds/{guild_id}/messages/search"), query)
            .await
    }

    pub async fn search_channel(&self, channel_id: &str, query: &str) -> Result<Vec<Message>> {
        self.search(
            &format!("/channels/{channel_id}/messages/search"),
            query,
        )
        .await
    }

    pub async fn send_typing(&self, channel_id: &str) -> Result<()> {
        self.send_unit(
            reqwest::Method::POST,
            &format!("/channels/{channel_id}/typing"),
            None,
        )
        .await
    }

    /// Marks the channel read up to `message_id` so other clients drop their badge.
    pub async fn ack_message(&self, channel_id: &str, message_id: &str) -> Result<()> {
        self.send_unit(
            reqwest::Method::POST,
            &format!("/channels/{channel_id}/messages/{message_id}/ack"),
            Some(json!({})),
        )
        .await
    }

    pub async fn add_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<()> {
        self.send_unit(
            reqwest::Method::PUT,
            &format!(
                "/channels/{channel_id}/messages/{message_id}/reactions/{}/@me",
                encode_segment(emoji)
            ),
            None,
        )
        .await
    }

    pub async fn remove_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<()> {
        self.send_unit(
            reqwest::Method::DELETE,
            &format!(
                "/channels/{channel_id}/messages/{message_id}/reactions/{}/@me",
                encode_segment(emoji)
            ),
            None,
        )
        .await
    }
}

fn truncate(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

/// Percent-encodes a path segment, keeping the characters discord uses for
/// custom emoji (`name:id`) intact.
fn encode_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
