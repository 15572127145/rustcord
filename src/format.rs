//! Turns discord message content into plain text plus styled byte ranges.
//!
//! gpui text is laid out as one string with per-range highlights, so markdown
//! markers are stripped here and the styling is handed back as ranges over the
//! returned text. this intentionally covers the markup that shows up in chat,
//! not the full discord-flavoured markdown spec.

use std::collections::HashMap;
use std::ops::Range;

use gpui::{FontStyle, FontWeight, HighlightStyle, StrikethroughStyle, UnderlineStyle, px, rgb};

const CODE_BG: u32 = 0x1e1f22;
const CODE_TEXT: u32 = 0xe3e5e8;
const LINK: u32 = 0x00a8fc;
const MUTED: u32 = 0x949ba4;
const MENTION_BG: u32 = 0x3c4270;
const MENTION_TEXT: u32 = 0xdee0fc;
const SPOILER_BG: u32 = 0x232428;
const SPOILER_TEXT: u32 = 0x232428;

/// Names used to turn `<@id>` style tokens into something readable.
#[derive(Debug, Default)]
pub struct Names {
    pub users: HashMap<String, String>,
    pub channels: HashMap<String, String>,
    pub roles: HashMap<String, String>,
}

impl Names {
    pub fn user(&self, id: &str) -> Option<&str> {
        self.users.get(id).map(String::as_str)
    }

    pub fn channel(&self, id: &str) -> Option<&str> {
        self.channels.get(id).map(String::as_str)
    }

    pub fn role(&self, id: &str) -> Option<&str> {
        self.roles.get(id).map(String::as_str)
    }
}

pub type Highlights = Vec<(Range<usize>, HighlightStyle)>;

/// `content` with markup removed, plus the style ranges over it.
pub fn render(content: &str, names: &Names) -> (String, Highlights) {
    let mut out = Emitter::default();
    let mut in_fence = false;
    let mut emitted = false;

    for line in content.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if emitted {
            out.push("\n", Style::default());
        }
        emitted = true;

        if in_fence {
            out.push(line, Style::default().code());
            continue;
        }

        let trimmed = line.trim_start();
        if trimmed.starts_with('>') {
            let quote = trimmed.trim_start_matches('>').trim_start();
            out.push("▏ ", Style::default().muted());
            parse(quote, Style::default().muted(), &mut out, names);
            continue;
        }

        parse(line, Style::default(), &mut out, names);
    }

    (out.text, out.highlights)
}

#[derive(Clone, Copy, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    spoiler: bool,
    link: bool,
    muted: bool,
    mention: bool,
}

impl Style {
    fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    fn italic(self) -> Self {
        Self {
            italic: true,
            ..self
        }
    }

    fn strike(self) -> Self {
        Self {
            strike: true,
            ..self
        }
    }

    fn code(self) -> Self {
        Self { code: true, ..self }
    }

    fn spoiler(self) -> Self {
        Self {
            spoiler: true,
            ..self
        }
    }

    fn link(self) -> Self {
        Self { link: true, ..self }
    }

    fn muted(self) -> Self {
        Self { muted: true, ..self }
    }

    fn mention(self) -> Self {
        Self {
            mention: true,
            ..self
        }
    }

    fn is_plain(self) -> bool {
        !self.bold
            && !self.italic
            && !self.strike
            && !self.code
            && !self.spoiler
            && !self.link
            && !self.muted
            && !self.mention
    }

    fn highlight(self) -> HighlightStyle {
        let mut highlight = HighlightStyle::default();
        if self.bold {
            highlight.font_weight = Some(FontWeight::BOLD);
        }
        if self.italic {
            highlight.font_style = Some(FontStyle::Italic);
        }
        if self.strike {
            highlight.strikethrough = Some(StrikethroughStyle::default());
        }
        if self.code {
            highlight.background_color = Some(rgb(CODE_BG).into());
            highlight.color = Some(rgb(CODE_TEXT).into());
        }
        if self.spoiler {
            highlight.background_color = Some(rgb(SPOILER_BG).into());
            highlight.color = Some(rgb(SPOILER_TEXT).into());
        }
        if self.muted {
            highlight.color = Some(rgb(MUTED).into());
        }
        if self.mention {
            highlight.background_color = Some(rgb(MENTION_BG).into());
            highlight.color = Some(rgb(MENTION_TEXT).into());
        }
        if self.link {
            highlight.color = Some(rgb(LINK).into());
            highlight.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                ..Default::default()
            });
        }
        highlight
    }
}

#[derive(Default)]
struct Emitter {
    text: String,
    highlights: Highlights,
}

impl Emitter {
    fn push(&mut self, value: &str, style: Style) {
        if value.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(value);
        if !style.is_plain() {
            self.highlights.push((start..self.text.len(), style.highlight()));
        }
    }

    fn push_char(&mut self, value: char, style: Style) {
        let mut buffer = [0u8; 4];
        self.push(value.encode_utf8(&mut buffer), style);
    }
}

fn parse(mut text: &str, style: Style, out: &mut Emitter, names: &Names) {
    while !text.is_empty() {
        let Some(index) = text.find(['\\', '`', '*', '_', '~', '|', '<', 'h']) else {
            out.push(text, style);
            return;
        };
        if index > 0 {
            out.push(&text[..index], style);
            text = &text[index..];
        }

        if let Some(rest) = text.strip_prefix('\\') {
            if let Some(next) = rest.chars().next() {
                out.push_char(next, style);
                text = &rest[next.len_utf8()..];
            } else {
                out.push_char('\\', style);
                text = rest;
            }
            continue;
        }

        if let Some(rest) = text.strip_prefix('`') {
            if let Some(end) = rest.find('`') {
                out.push(&rest[..end], style.code());
                text = &rest[end + 1..];
            } else {
                out.push_char('`', style);
                text = rest;
            }
            continue;
        }

        // emphasis needs a non-space right after the opener and before the
        // closer, otherwise "2 * 3 * 4" turns into italics
        let markers: [(&str, fn(Style) -> Style, bool); 7] = [
            ("***", |s| s.bold().italic(), true),
            ("**", Style::bold, true),
            ("__", Style::bold, true),
            ("~~", Style::strike, false),
            ("||", Style::spoiler, false),
            ("*", Style::italic, true),
            ("_", Style::italic, true),
        ];
        let mut matched = false;
        for (marker, apply, needs_tight) in markers {
            if !text.starts_with(marker) {
                continue;
            }
            let rest = &text[marker.len()..];
            let Some(end) = rest.find(marker) else {
                continue;
            };
            if end == 0 {
                continue;
            }
            let inner = &rest[..end];
            if needs_tight {
                let opens = rest
                    .chars()
                    .next()
                    .map(|c| !c.is_whitespace())
                    .unwrap_or(false);
                let closes = inner
                    .chars()
                    .last()
                    .map(|c| !c.is_whitespace())
                    .unwrap_or(false);
                if !opens || !closes {
                    continue;
                }
            }
            parse(inner, apply(style), out, names);
            text = &rest[end + marker.len()..];
            matched = true;
            break;
        }
        if matched {
            continue;
        }

        if text.starts_with('<') {
            if let Some(consumed) = parse_angle(text, style, out, names) {
                text = &text[consumed..];
                continue;
            }
        }

        if text.starts_with("https://") || text.starts_with("http://") {
            let end = text
                .find(char::is_whitespace)
                .unwrap_or(text.len());
            let url = text[..end].trim_end_matches([',', '.', '!', '?', ')', ']', '"', '\'']);
            out.push(url, style.link());
            text = &text[url.len()..];
            continue;
        }

        let mut chars = text.chars();
        if let Some(next) = chars.next() {
            out.push_char(next, style);
            text = &text[next.len_utf8()..];
        } else {
            break;
        }
    }
}

/// Handles `<...>` tokens (mentions, links, custom emoji, timestamps).
/// Returns how many bytes were consumed, or `None` when it's not a token we
/// understand and the caller should print the `<` literally.
fn parse_angle(text: &str, style: Style, out: &mut Emitter, names: &Names) -> Option<usize> {
    let end = text.find('>')?;
    let inner = &text[1..end];
    let consumed = end + 1;

    if let Some(id) = inner.strip_prefix("@&") {
        out.push_char('@', style.mention());
        out.push(names.role(id).unwrap_or("role"), style.mention());
        return Some(consumed);
    }
    if let Some(id) = inner.strip_prefix('@') {
        let id = id.strip_prefix('!').unwrap_or(id);
        out.push_char('@', style.mention());
        out.push(names.user(id).unwrap_or("user"), style.mention());
        return Some(consumed);
    }
    if let Some(id) = inner.strip_prefix('#') {
        out.push_char('#', style.mention());
        out.push(names.channel(id).unwrap_or("channel"), style.mention());
        return Some(consumed);
    }
    if let Some(name) = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':')) {
        if let Some((name, id)) = name.split_once(':') {
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                // keep the token verbatim; the ui swaps in the cdn image
                out.push(&text[..consumed], style);
                let _ = name;
                return Some(consumed);
            }
        }
    }
    if let Some(stamp) = inner.strip_prefix("t:") {
        let seconds = stamp.split(':').next()?.parse::<i64>().ok()?;
        out.push(&format_timestamp(seconds), style.muted());
        return Some(consumed);
    }
    if inner.starts_with("https://") || inner.starts_with("http://") {
        out.push(inner, style.link());
        return Some(consumed);
    }
    None
}

/// `<:name:id>` / `<a:name:id>` -> `(name, id)`.
pub fn custom_emoji(token: &str) -> Option<(String, String)> {
    let inner = token
        .strip_prefix("<:")
        .or_else(|| token.strip_prefix("<a:"))?
        .strip_suffix('>')?;
    let (name, id) = inner.split_once(':')?;
    if name.is_empty() || id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((name.to_string(), id.to_string()))
}

pub fn has_custom_emoji(text: &str) -> bool {
    text.contains("<:")
        || text.contains("<a:")
}

/// Highlight ranges clipped to `slice`, rebased to start at 0. used when the
/// renderer splits text into tokens so emoji images can sit inline.
pub fn clip_highlights(
    highlights: &[(Range<usize>, HighlightStyle)],
    slice: Range<usize>,
) -> Highlights {
    let mut clipped = Vec::new();
    for (range, style) in highlights {
        let start = range.start.max(slice.start);
        let end = range.end.min(slice.end);
        if start < end {
            clipped.push((start - slice.start..end - slice.start, *style));
        }
    }
    clipped
}

/// unix seconds -> `YYYY-MM-DD HH:MM UTC`, no date crate needed.
fn format_timestamp(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let minutes = seconds.rem_euclid(86_400) / 60;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        minutes / 60,
        minutes % 60
    )
}

/// Howard Hinnant's civil-from-days.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &str) -> String {
        render(content, &Names::default()).0
    }

    #[test]
    fn strips_inline_markers() {
        assert_eq!(text("**bold** and *italic*"), "bold and italic");
        assert_eq!(text("~~gone~~ and ||secret||"), "gone and secret");
        assert_eq!(text("a `code span` b"), "a code span b");
        assert_eq!(text("***both***"), "both");
    }

    #[test]
    fn keeps_unmatched_markers() {
        assert_eq!(text("2 * 3 * 4"), "2 * 3 * 4");
        assert_eq!(text("a ` b"), "a ` b");
    }

    #[test]
    fn handles_fences_and_quotes() {
        assert_eq!(text("```\nlet x = 1;\n```"), "let x = 1;");
        assert_eq!(text("> quoted"), "▏ quoted");
    }

    #[test]
    fn resolves_mentions() {
        let mut names = Names::default();
        names.users.insert("1".into(), "max".into());
        names.channels.insert("2".into(), "general".into());
        let (out, _) = render("<@1> hi <#2>", &names);
        assert_eq!(out, "@max hi #general");
    }

    #[test]
    fn drops_link_brackets() {
        assert_eq!(text("<https://example.com/x>"), "https://example.com/x");
        // the trailing period stays plain text, the link itself ends before it
        assert_eq!(text("see https://example.com."), "see https://example.com.");
        assert_eq!(
            text("go https://example.com/x now"),
            "go https://example.com/x now"
        );
    }

    #[test]
    fn highlights_are_sorted_and_bounded() {
        let (out, highlights) = render("**hi** there", &Names::default());
        assert_eq!(out, "hi there");
        let mut last = 0;
        for (range, _) in highlights {
            assert!(range.start >= last);
            assert!(range.end <= out.len());
            last = range.end;
        }
    }

    #[test]
    fn keeps_custom_emoji_tokens_for_the_ui() {
        let (out, _) = render("hi <:blob:123456>!", &Names::default());
        assert_eq!(out, "hi <:blob:123456>!");
        assert!(has_custom_emoji(&out));
        assert_eq!(
            custom_emoji("<:blob:123456>"),
            Some(("blob".to_string(), "123456".to_string()))
        );
        assert_eq!(custom_emoji("<a:party:999>").unwrap().0, "party");
        assert_eq!(custom_emoji("<:blob:notanid>"), None);
        assert!(!has_custom_emoji("plain text"));
    }

    #[test]
    fn clips_highlights_to_a_slice() {
        let (_, highlights) = render("**bold** and plain", &Names::default());
        let clipped = clip_highlights(&highlights, 0..4);
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped[0].0, 0..4);
        assert!(clip_highlights(&highlights, 9..14).is_empty());
    }

    #[test]
    fn formats_unix_timestamps() {
        assert_eq!(format_timestamp(1_766_000_000), "2025-12-17 19:33 UTC");
    }
}

/// Strips characters that must never reach an input field.
///
/// gpui hands us `keystroke.key_char` verbatim, and on x11/wayland some chords
/// (ctrl+letter, and compose/input-method events) yield C0/C1 control
/// characters. `ctrl+l` arrives as `0x0c`, which used to be inserted as a
/// visible glyph. newline and tab are the only controls a field should hold.
pub fn typable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

#[cfg(test)]
mod typable_tests {
    use super::typable;

    #[test]
    fn drops_control_characters() {
        assert_eq!(typable("\u{c}"), "");
        assert_eq!(typable("\r"), "");
        assert_eq!(typable("\u{1b}"), "");
        assert_eq!(typable("\u{0}"), "");
    }

    #[test]
    fn keeps_newline_and_tab() {
        assert_eq!(typable("a\nb"), "a\nb");
        assert_eq!(typable("a\tb"), "a\tb");
    }

    #[test]
    fn keeps_printable_text() {
        assert_eq!(typable("hi there"), "hi there");
        assert_eq!(typable("é"), "é");
    }

    #[test]
    fn mixed_runs_keep_the_printable_part() {
        assert_eq!(typable("a\u{c}b"), "ab");
        assert_eq!(typable("\u{c}\u{c}\u{c}"), "");
    }
}
