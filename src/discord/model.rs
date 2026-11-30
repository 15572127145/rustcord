use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub discriminator: Option<String>,
    #[serde(default)]
    pub bot: bool,
    #[serde(default)]
    pub avatar: Option<String>,
}

impl User {
    pub fn display_name(&self) -> &str {
        self.global_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.username)
    }

    pub fn initials(&self) -> String {
        self.display_name()
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_string())
    }

    /// CDN url for the avatar, if the account has one.
    pub fn avatar_url(&self, size: u16) -> Option<String> {
        self.avatar
            .as_ref()
            .filter(|hash| !hash.is_empty())
            .map(|hash| format!("https://cdn.discordapp.com/avatars/{}/{hash}.png?size={size}", self.id))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Guild {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
}

impl Guild {
    pub fn initials(&self) -> String {
        self.name
            .split_whitespace()
            .filter_map(|word| word.chars().next())
            .take(2)
            .collect::<String>()
            .to_uppercase()
    }

    pub fn icon_url(&self, size: u16) -> Option<String> {
        self.icon
            .as_ref()
            .filter(|hash| !hash.is_empty())
            .map(|hash| format!("https://cdn.discordapp.com/icons/{}/{hash}.png?size={size}", self.id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(from = "u8")]
pub enum ChannelKind {
    Text,
    Dm,
    Voice,
    GroupDm,
    Category,
    Announcement,
    Thread,
    Stage,
    Forum,
    Other,
}

impl From<u8> for ChannelKind {
    fn from(value: u8) -> Self {
        match value {
            0 => ChannelKind::Text,
            1 => ChannelKind::Dm,
            2 => ChannelKind::Voice,
            3 => ChannelKind::GroupDm,
            4 => ChannelKind::Category,
            5 => ChannelKind::Announcement,
            10..=12 => ChannelKind::Thread,
            13 => ChannelKind::Stage,
            15 | 16 => ChannelKind::Forum,
            _ => ChannelKind::Other,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(rename = "type", default = "default_channel_kind")]
    pub kind: ChannelKind,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub position: Option<i64>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub guild_id: Option<String>,
    #[serde(default)]
    pub last_message_id: Option<String>,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default)]
    pub recipients: Vec<User>,
}

fn default_channel_kind() -> ChannelKind {
    ChannelKind::Other
}

impl Channel {
    pub fn display_name(&self) -> String {
        if let Some(name) = self.name.as_ref().filter(|name| !name.is_empty()) {
            return name.clone();
        }
        if self.recipients.is_empty() {
            return "unknown-channel".to_string();
        }
        self.recipients
            .iter()
            .map(|user| user.display_name().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn is_text_like(&self) -> bool {
        matches!(
            self.kind,
            ChannelKind::Text | ChannelKind::Announcement | ChannelKind::Thread
        )
    }

    pub fn is_voice(&self) -> bool {
        matches!(self.kind, ChannelKind::Voice | ChannelKind::Stage)
    }

    pub fn is_category(&self) -> bool {
        self.kind == ChannelKind::Category
    }

    pub fn is_forum(&self) -> bool {
        self.kind == ChannelKind::Forum
    }

    /// Prefix shown in front of the channel name in the sidebar.
    pub fn sigil(&self) -> &'static str {
        if self.is_voice() {
            "~"
        } else if self.kind == ChannelKind::Forum {
            "≡"
        } else {
            "#"
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Attachment {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub content_type: Option<String>,
}

impl Attachment {
    pub fn human_size(&self) -> String {
        let size = self.size as f64;
        if size >= 1024.0 * 1024.0 {
            format!("{:.1} mb", size / (1024.0 * 1024.0))
        } else if size >= 1024.0 {
            format!("{:.0} kb", size / 1024.0)
        } else {
            format!("{} b", self.size)
        }
    }

    pub fn is_image(&self) -> bool {
        self.content_type
            .as_deref()
            .map(|kind| kind.starts_with("image/"))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EmbedAuthor {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EmbedField {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub inline: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EmbedMedia {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EmbedFooter {
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Embed {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub author: Option<EmbedAuthor>,
    #[serde(default)]
    pub footer: Option<EmbedFooter>,
    #[serde(default)]
    pub image: Option<EmbedMedia>,
    #[serde(default)]
    pub thumbnail: Option<EmbedMedia>,
    #[serde(default)]
    pub fields: Vec<EmbedField>,
}

impl Embed {
    pub fn accent(&self) -> u32 {
        self.color.unwrap_or(0x4f545c)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Role {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: u32,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub hoist: bool,
}

/// A guild folder as stored in the user's settings. `guild_ids` is in rail order.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct GuildFolder {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default)]
    pub guild_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuildMember {
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub roles: Vec<String>,
}

impl GuildMember {
    pub fn display_name(&self) -> Option<String> {
        self.nick
            .clone()
            .filter(|nick| !nick.is_empty())
            .or_else(|| self.user.as_ref().map(|user| user.display_name().to_string()))
    }
}

/// One entry of `/users/@me/relationships`. `kind` is discord's number: 1
/// friend, 2 blocked, 3 incoming request, 4 outgoing request.
#[derive(Debug, Clone, Deserialize)]
pub struct Relationship {
    pub id: String,
    #[serde(default, rename = "type")]
    pub kind: u8,
    pub user: User,
}

impl Relationship {
    pub fn is_friend(&self) -> bool {
        self.kind == 1
    }

    pub fn is_blocked(&self) -> bool {
        self.kind == 2
    }

    pub fn is_incoming(&self) -> bool {
        self.kind == 3
    }

    pub fn is_outgoing(&self) -> bool {
        self.kind == 4
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Presence {
    #[serde(default)]
    pub guild_id: Option<String>,
    pub user: User,
    #[serde(default)]
    pub status: String,
}

/// One entry of `VOICE_STATE_UPDATE` or of a guild's `voice_states`. there is no
/// audio here, it only says who sits in which voice channel.
#[derive(Debug, Clone, Deserialize)]
pub struct VoiceState {
    #[serde(default)]
    pub guild_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub self_mute: bool,
    #[serde(default)]
    pub self_deaf: bool,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub deaf: bool,
    #[serde(default)]
    pub member: Option<GuildMember>,
}

impl VoiceState {
    pub fn display_name(&self) -> Option<String> {
        self.member.as_ref().and_then(GuildMember::display_name)
    }

    pub fn is_muted(&self) -> bool {
        self.self_mute || self.mute
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Emoji {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub animated: bool,
}

impl Emoji {
    pub fn key(&self) -> String {
        match (self.name.as_deref(), self.id.as_deref()) {
            (Some(name), Some(id)) => format!("{name}:{id}"),
            (Some(name), None) => name.to_string(),
            (None, Some(id)) => id.to_string(),
            (None, None) => "?".to_string(),
        }
    }

    /// How the emoji is drawn in the reaction chip. custom emoji have no local
    /// image here, so fall back to their name.
    pub fn label(&self) -> String {
        match self.name.as_deref() {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => "?".to_string(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Reaction {
    #[serde(default)]
    pub count: u32,
    #[serde(default, rename = "me")]
    pub reacted: bool,
    pub emoji: Emoji,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Message {
    pub id: String,
    #[serde(default)]
    pub channel_id: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub edited_timestamp: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: u8,
    pub author: User,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub mention_everyone: bool,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub embeds: Vec<Embed>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub mentions: Vec<User>,
    #[serde(default)]
    pub referenced_message: Option<Box<Message>>,
}

impl Message {
    /// Discord timestamps look like `2026-11-25T12:45:43.123000+00:00`.
    pub fn short_time(&self) -> String {
        let time = self.timestamp.get(11..16).unwrap_or("");
        if time.is_empty() {
            String::new()
        } else {
            format!("{time} UTC")
        }
    }

    pub fn day(&self) -> &str {
        self.timestamp.get(..10).unwrap_or("")
    }

    pub fn minutes(&self) -> Option<i64> {
        self.timestamp
            .get(..16)
            .and_then(parse_utc_minutes)
            .or_else(|| parse_utc_minutes(&self.timestamp))
    }

    pub fn edited(&self) -> bool {
        self.edited_timestamp.is_some()
    }

    /// True when the message carries nothing a user can read (a bare join
    /// notice, or a payload we don't render yet).
    pub fn is_empty_visual(&self) -> bool {
        self.content.trim().is_empty() && self.attachments.is_empty() && self.embeds.is_empty()
    }

    pub fn apply_reaction(&mut self, emoji: &Emoji, add: bool) {
        let key = emoji.key();
        if add {
            if let Some(reaction) = self
                .reactions
                .iter_mut()
                .find(|reaction| reaction.emoji.key() == key)
            {
                reaction.count += 1;
            } else {
                self.reactions.push(Reaction {
                    count: 1,
                    reacted: false,
                    emoji: emoji.clone(),
                });
            }
        } else if let Some(index) = self
            .reactions
            .iter()
            .position(|reaction| reaction.emoji.key() == key)
        {
            self.reactions[index].count = self.reactions[index].count.saturating_sub(1);
            if self.reactions[index].count == 0 {
                self.reactions.remove(index);
            }
        }
    }
}

/// `YYYY-MM-DDTHH:MM` -> minutes since the epoch. good enough for message
/// grouping and date dividers, no chrono needed.
fn parse_utc_minutes(timestamp: &str) -> Option<i64> {
    let date = timestamp.get(..10)?;
    let time = timestamp.get(11..16)?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    let hour: i64 = time.get(..2)?.parse().ok()?;
    let minute: i64 = time.get(3..5)?.parse().ok()?;
    Some(days_from_civil(year, month, day) * 1440 + hour * 60 + minute)
}

/// Howard Hinnant's days-from-civil, so we don't pull in a date crate.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dm_channel_with_recipients() {
        let json = r#"{
            "id": "1", "type": 1, "last_message_id": "9", "flags": 0,
            "recipients": [
                {"id": "2", "username": "discord", "global_name": "Discord", "discriminator": "0000", "bot": true}
            ]
        }"#;
        let channel: Channel = serde_json::from_str(json).unwrap();
        assert_eq!(channel.kind, ChannelKind::Dm);
        assert_eq!(channel.display_name(), "Discord");
        assert!(!channel.is_text_like());
    }

    #[test]
    fn parses_guild_text_channel() {
        let json = r#"{"id":"3","type":0,"name":"general","position":2,"parent_id":"4"}"#;
        let channel: Channel = serde_json::from_str(json).unwrap();
        assert_eq!(channel.kind, ChannelKind::Text);
        assert_eq!(channel.display_name(), "general");
        assert!(channel.is_text_like());
        assert_eq!(channel.sigil(), "#");
    }

    #[test]
    fn voice_channels_are_not_text_like() {
        let json = r#"{"id":"4","type":2,"name":"lounge"}"#;
        let channel: Channel = serde_json::from_str(json).unwrap();
        assert!(channel.is_voice());
        assert!(!channel.is_text_like());
        assert_eq!(channel.sigil(), "~");
    }

    #[test]
    fn message_time_is_utc_hhmm() {
        let json = r#"{
            "id": "5", "channel_id": "6", "content": "hi",
            "timestamp": "2026-11-25T12:45:43.123000+00:00",
            "author": {"id": "7", "username": "max"}
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert_eq!(message.short_time(), "12:45 UTC");
        assert_eq!(message.author.display_name(), "max");
        assert_eq!(message.day(), "2026-11-25");
        assert!(message.minutes().is_some());
    }

    #[test]
    fn minutes_are_monotonic() {
        let earlier = parse_utc_minutes("2026-11-25T12:45:00.000000+00:00").unwrap();
        let later = parse_utc_minutes("2026-11-25T12:47:00.000000+00:00").unwrap();
        assert_eq!(later - earlier, 2);
    }

    #[test]
    fn parses_rich_message() {
        let json = r#"{
            "id": "10", "channel_id": "11", "content": "look",
            "timestamp": "2026-11-25T12:45:43.123000+00:00",
            "author": {"id": "12", "username": "max"},
            "attachments": [{"id": "a", "filename": "cat.png", "url": "https://x/cat.png", "size": 2048, "content_type": "image/png"}],
            "embeds": [{"type": "rich", "title": "hi", "description": "there", "color": 16711680}],
            "reactions": [{"count": 2, "me": true, "emoji": {"name": "\ud83d\udc4d"}}],
            "mentions": [{"id": "13", "username": "someone"}]
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert_eq!(message.attachments[0].human_size(), "2 kb");
        assert!(message.attachments[0].is_image());
        assert_eq!(message.embeds[0].accent(), 0xff0000);
        assert!(message.reactions[0].reacted);
        assert_eq!(message.mentions[0].username, "someone");
        assert!(!message.is_empty_visual());
    }

    #[test]
    fn reactions_are_merged_by_emoji() {
        let json = r#"{
            "id": "20", "channel_id": "21", "content": "x",
            "timestamp": "2026-11-25T12:45:43.123000+00:00",
            "author": {"id": "22", "username": "max"}
        }"#;
        let mut message: Message = serde_json::from_str(json).unwrap();
        let emoji = Emoji {
            id: None,
            name: Some("👍".to_string()),
            animated: false,
        };
        message.apply_reaction(&emoji, true);
        message.apply_reaction(&emoji, true);
        assert_eq!(message.reactions.len(), 1);
        assert_eq!(message.reactions[0].count, 2);
        message.apply_reaction(&emoji, false);
        assert_eq!(message.reactions[0].count, 1);
        message.apply_reaction(&emoji, false);
        assert!(message.reactions.is_empty());
    }

    #[test]
    fn user_falls_back_to_username_without_global_name() {
        let json = r#"{"id":"8","username":"wild.panther","global_name":null}"#;
        let user: User = serde_json::from_str(json).unwrap();
        assert_eq!(user.display_name(), "wild.panther");
        assert_eq!(user.initials(), "W");
    }
}
