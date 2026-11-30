use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::model::{Channel, Guild, Message, Relationship, User};

const API_BASE: &str = "https://discord.com/api/v10";

/// Overridable so tests can point the client at a local server instead of
/// hammering discord with a real account.
fn api_base() -> String {
    std::env::var("RUSTCORD_API_BASE").unwrap_or_else(|_| API_BASE.to_string())
}
const MAX_ATTEMPTS: usize = 3;
/// A 429 can ask for minutes; sleeping the real amount is what keeps the
/// account alive. Only cap absurd values so the worker cannot wedge forever.
const MAX_RETRY_AFTER_SECS: f64 = 900.0;

/// What discord's `X-RateLimit-*` headers told us about one route.
#[derive(Clone, Copy, Default)]
struct Bucket {
    remaining: u32,
    reset_at: Option<Instant>,
}

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    token: String,
    buckets: Arc<Mutex<HashMap<String, Bucket>>>,
    global_until: Arc<Mutex<Option<Instant>>>,
}

impl Api {
    pub fn new(token: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(super::client_props::user_agent())
            .build()
            .expect("failed to build http client");
        Self {
            http,
            token: token.into(),
            buckets: Arc::new(Mutex::new(HashMap::new())),
            global_until: Arc::new(Mutex::new(None)),
        }
    }

    /// Route key with snowflakes folded away, so every message send shares one
    /// bucket instead of each id getting its own (which defeats the limiter).
    fn route_key(method: &reqwest::Method, path: &str) -> String {
        let path = path.split('?').next().unwrap_or(path);
        let mut out = String::with_capacity(path.len() + 1);
        out.push('/');
        for (index, segment) in path.split('/').filter(|s| !s.is_empty()).enumerate() {
            if index > 0 {
                out.push('/');
            }
            if segment.len() >= 15 && segment.bytes().all(|b| b.is_ascii_digit()) {
                out.push_str(":id");
            } else {
                out.push_str(segment);
            }
        }
        format!("{} {out}", method.as_str())
    }

    /// Sleeps until the route's bucket (or a global limit) allows another call.
    async fn wait_for_budget(&self, key: &str) {
        let wait = {
            let now = Instant::now();
            let mut wait = self
                .global_until
                .lock()
                .ok()
                .and_then(|global| *global)
                .filter(|until| *until > now)
                .map(|until| until - now);

            if let Ok(buckets) = self.buckets.lock() {
                if let Some(bucket) = buckets.get(key) {
                    if bucket.remaining == 0 {
                        if let Some(reset) = bucket.reset_at.filter(|reset| *reset > now) {
                            let bucket_wait = reset - now;
                            wait = Some(wait.map_or(bucket_wait, |wait| wait.max(bucket_wait)));
                        }
                    }
                }
            }
            wait
        };

        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
        }
    }

    fn record_limits(&self, key: &str, response: &reqwest::Response) {
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };

        let Some(remaining) = header("x-ratelimit-remaining").and_then(|value| value.parse().ok())
        else {
            return;
        };
        let reset_at = header("x-ratelimit-reset-after")
            .and_then(|value| value.parse::<f64>().ok())
            .map(|seconds| Instant::now() + Duration::from_secs_f64(seconds.min(60.0)));

        if header("x-ratelimit-global") == Some("true") {
            if let Ok(mut global) = self.global_until.lock() {
                *global = reset_at;
            }
        }

        if let Ok(mut buckets) = self.buckets.lock() {
            buckets.insert(
                key.to_string(),
                Bucket {
                    remaining,
                    reset_at,
                },
            );
        }
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<String> {
        let key = Self::route_key(&method, path);
        for attempt in 1..=MAX_ATTEMPTS {
            self.wait_for_budget(&key).await;

            let mut request = self
                .http
                .request(method.clone(), format!("{}{path}", api_base()))
                .header(reqwest::header::AUTHORIZATION, &self.token)
                .header("x-super-properties", super::client_props::encoded())
                .header("x-discord-locale", super::client_props::LOCALE);
            if let Some(body) = body.as_ref() {
                request = request.json(body);
            }

            let response = request.send().await.context("request failed")?;
            let status = response.status();
            self.record_limits(&key, &response);
            let text = response.text().await.unwrap_or_default();

            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value["retry_after"].as_f64())
                    .unwrap_or(1.0);
                let wait = Duration::from_secs_f64(retry_after.clamp(0.0, MAX_RETRY_AFTER_SECS));
                if text.contains("\"global\": true") || text.contains("\"global\":true") {
                    if let Ok(mut global) = self.global_until.lock() {
                        *global = Some(Instant::now() + wait);
                    }
                } else if let Ok(mut buckets) = self.buckets.lock() {
                    buckets.insert(
                        key.clone(),
                        Bucket {
                            remaining: 0,
                            reset_at: Some(Instant::now() + wait),
                        },
                    );
                }
                if attempt == MAX_ATTEMPTS {
                    bail!("rate limited by discord ({retry_after:.1}s)");
                }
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

    /// Public (archived or active) threads of a forum channel.
    pub async fn forum_threads(&self, channel_id: &str) -> Result<Vec<Channel>> {
        let response: serde_json::Value = self
            .send(
                reqwest::Method::GET,
                &format!("/channels/{channel_id}/threads?limit=25"),
                None,
            )
            .await?;
        Ok(response["threads"]
            .as_array()
            .map(|threads| {
                threads
                    .iter()
                    .filter_map(|thread| serde_json::from_value::<Channel>(thread.clone()).ok())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Creates a forum post (a thread with a starter message).
    pub async fn create_forum_post(
        &self,
        channel_id: &str,
        name: &str,
        content: &str,
    ) -> Result<Channel> {
        self.send(
            reqwest::Method::POST,
            &format!("/channels/{channel_id}/threads"),
            Some(json!({
                "name": name,
                "message": { "content": content },
            })),
        )
        .await
    }

    /// Guild folders + guild order live in the user settings blob.
    pub async fn user_settings(&self) -> Result<Vec<serde_json::Value>> {
        let response: serde_json::Value = self
            .send(reqwest::Method::GET, "/users/@me/settings", None)
            .await?;
        Ok(response["guild_folders"]
            .as_array()
            .cloned()
            .unwrap_or_default())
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

    /// Sends a friend request. A snowflake targets the user directly; anything
    /// else is treated as `username` or `username#discriminator`.
    pub async fn send_friend_request(&self, target: &str) -> Result<()> {
        let target = target.trim().trim_start_matches('@');
        if target.len() >= 15 && target.bytes().all(|b| b.is_ascii_digit()) {
            return self
                .send_unit(
                    reqwest::Method::PUT,
                    &format!("/users/@me/relationships/{target}"),
                    Some(json!({ "type": 1 })),
                )
                .await;
        }

        let (username, discriminator) = match target.split_once('#') {
            Some((username, discriminator)) => (username, discriminator),
            None => (target, ""),
        };
        if username.is_empty() {
            bail!("enter a discord username or user id");
        }
        self.send_unit(
            reqwest::Method::POST,
            "/users/@me/relationships",
            Some(json!({
                "username": username,
                "discriminator": discriminator,
            })),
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

    /// Uploads one local file with an empty message body.
    pub async fn upload_file(&self, channel_id: &str, path: &str) -> Result<Message> {
        let path = std::path::Path::new(path);
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_string();
        let bytes = std::fs::read(path)
            .with_context(|| format!("could not read {path:?}"))?;

        let payload = json!({
            "content": "",
            "attachments": [{ "id": 0, "filename": filename }],
        });
        let part = reqwest::multipart::Part::bytes(bytes).file_name(filename);
        let form = reqwest::multipart::Form::new()
            .text("payload_json", payload.to_string())
            .part("files[0]", part);

        let response = self
            .http
            .post(format!("{}/channels/{channel_id}/messages", api_base()))
            .header(reqwest::header::AUTHORIZATION, &self.token)
            .multipart(form)
            .send()
            .await
            .context("upload failed")?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("discord returned {status}: {}", truncate(&text, 300));
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse response: {}", truncate(&text, 300)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// The api base is process-global, so these tests must not overlap.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Minimal http stub serving `responses` in order (last one repeats).
    /// Returns the base url and every raw request it saw.
    fn stub_server(
        responses: Vec<String>,
    ) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: std::sync::Arc<Mutex<Vec<String>>> = Default::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for (index, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 16384];
                let Ok(read) = stream.read(&mut buffer) else {
                    continue;
                };
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer[..read]).to_string());
                let response = responses
                    .get(index)
                    .unwrap_or_else(|| responses.last().expect("at least one response"));
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}/v10"), seen)
    }

    fn response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn run_with_base<T>(base: &str, body: impl FnOnce() -> T) -> T {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        unsafe { std::env::set_var("RUSTCORD_API_BASE", base) };
        let result = body();
        unsafe { std::env::remove_var("RUSTCORD_API_BASE") };
        result
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn requests_carry_a_coherent_fingerprint() {
        let (base, seen) =
            stub_server(vec![response("200 OK", r#"{"id":"1","username":"tester"}"#)]);

        run_with_base(&base, || {
            block_on(async {
                Api::new("fake.token.value").current_user().await.unwrap();
            });
        });

        let request = seen.lock().unwrap().first().cloned().unwrap_or_default();
        let lower = request.to_lowercase();
        assert!(lower.contains("authorization: fake.token.value"), "{request}");
        assert!(lower.contains("x-super-properties: "), "{request}");
        assert!(lower.contains("x-discord-locale: en-us"), "{request}");
        assert!(
            request.contains(&super::super::client_props::user_agent()),
            "user agent not sent: {request}"
        );
    }

    #[test]
    fn honors_the_full_retry_after() {
        let (base, seen) = stub_server(vec![
            response("429 Too Many Requests", r#"{"retry_after":0.6,"global":true}"#),
            response("200 OK", r#"{"id":"1","username":"x"}"#),
        ]);

        let started = Instant::now();
        run_with_base(&base, || {
            block_on(async {
                Api::new("fake").current_user().await.unwrap();
            });
        });
        let elapsed = started.elapsed();

        assert!(
            elapsed >= Duration::from_millis(500),
            "retried after only {elapsed:?}; should wait out retry_after"
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn route_key_folds_snowflakes() {
        let send = Api::route_key(
            &reqwest::Method::POST,
            "/channels/123456789012345678/messages",
        );
        let other = Api::route_key(
            &reqwest::Method::POST,
            "/channels/987654321098765432/messages",
        );
        assert_eq!(send, other);
        assert_eq!(send, "POST /channels/:id/messages");
    }
}
