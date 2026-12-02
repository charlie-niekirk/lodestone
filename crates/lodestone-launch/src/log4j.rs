//! Incremental parser for the game's stdout: log4j `XMLLayout` events (what Mojang's logging
//! configs print to the console) interleaved with plain text lines.
//!
//! Input arrives in arbitrary chunks; an event or a line split across reads is held back until
//! it is complete. Nothing here does I/O.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Severity of a log4j event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
    /// A level name this parser does not know.
    Unknown,
}

impl Level {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "TRACE" | "ALL" => Level::Trace,
            "DEBUG" => Level::Debug,
            "INFO" => Level::Info,
            "WARN" | "WARNING" => Level::Warn,
            "ERROR" => Level::Error,
            "FATAL" => Level::Fatal,
            _ => Level::Unknown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
            Level::Fatal => "FATAL",
            Level::Unknown => "UNKNOWN",
        }
    }
}

/// Which pipe a raw line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}

/// One unit of game output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogLine {
    /// A structured log4j event.
    Event {
        #[serde(with = "time::serde::rfc3339")]
        time: OffsetDateTime,
        level: Level,
        thread: String,
        logger: String,
        message: String,
        throwable: Option<String>,
    },
    /// A line that is not a log4j event (no logging config, JVM warnings, stderr, ...),
    /// without its line terminator.
    Raw { stream: Stream, text: String },
}

impl LogLine {
    /// The human-readable text: the message for events, the line for raw output.
    pub fn text(&self) -> &str {
        match self {
            LogLine::Event { message, .. } => message,
            LogLine::Raw { text, .. } => text,
        }
    }

    /// `[12:34:56] [Render thread/INFO] [net.minecraft.client.Minecraft]: message`, plus the
    /// throwable on following lines; raw lines verbatim.
    pub fn display(&self) -> String {
        match self {
            LogLine::Event {
                time,
                level,
                thread,
                logger,
                message,
                throwable,
            } => {
                let mut s = format!(
                    "[{:02}:{:02}:{:02}] [{thread}/{}] [{logger}]: {message}",
                    time.hour(),
                    time.minute(),
                    time.second(),
                    level.as_str()
                );
                if let Some(t) = throwable {
                    s.push('\n');
                    s.push_str(t.trim_end());
                }
                s
            }
            LogLine::Raw { text, .. } => text.clone(),
        }
    }
}

const EVENT_START: &[u8] = b"<log4j:Event";
const EVENT_END: &[u8] = b"</log4j:Event>";
const CDATA_START: &[u8] = b"<![CDATA[";
const CDATA_END: &[u8] = b"]]>";
/// A line longer than this without a newline is emitted as it is.
pub(crate) const MAX_LINE: usize = 64 * 1024;
/// An unterminated event longer than this is given up on and emitted as raw text.
const MAX_EVENT: usize = 4 * 1024 * 1024;

/// Turns stdout chunks into [`LogLine`]s.
#[derive(Debug, Default)]
pub struct Log4jParser {
    buf: Vec<u8>,
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

impl Log4jParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one chunk; returns everything that is now complete.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<LogLine> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            match find(&self.buf, EVENT_START, 0) {
                Some(start) => {
                    // Text before the event is complete: an event never starts inside a line
                    // of plain text that is still being written.
                    raw_lines(&self.buf[..start], true, &mut out);
                    match event_end(&self.buf, start) {
                        Some(end) => {
                            out.push(parse_event(&self.buf[start..end]));
                            self.buf.drain(..end);
                        }
                        None => {
                            self.buf.drain(..start);
                            if self.buf.len() > MAX_EVENT {
                                let all = std::mem::take(&mut self.buf);
                                raw_lines(&all, true, &mut out);
                            }
                            break;
                        }
                    }
                }
                None => {
                    // Keep a trailing partial line: it may be the start of an event.
                    match self.buf.iter().rposition(|b| *b == b'\n') {
                        Some(nl) => {
                            raw_lines(&self.buf[..=nl], false, &mut out);
                            self.buf.drain(..=nl);
                        }
                        None if self.buf.len() > MAX_LINE => {
                            let all = std::mem::take(&mut self.buf);
                            raw_lines(&all, true, &mut out);
                        }
                        None => {}
                    }
                    break;
                }
            }
        }
        out
    }

    /// End of input: whatever is left is emitted as raw text.
    pub fn finish(&mut self) -> Vec<LogLine> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.buf);
        raw_lines(&rest, true, &mut out);
        out
    }
}

/// Splits `bytes` into non-blank stdout lines. With `include_tail`, a final unterminated line
/// is included.
fn raw_lines(bytes: &[u8], include_tail: bool, out: &mut Vec<LogLine>) {
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    if !include_tail || bytes.ends_with(b"\n") {
        lines.pop();
    }
    for line in lines {
        let text = String::from_utf8_lossy(line);
        let text = text.trim_end_matches('\r');
        if !text.trim().is_empty() {
            out.push(LogLine::Raw {
                stream: Stream::Stdout,
                text: text.to_owned(),
            });
        }
    }
}

/// End (exclusive) of the event starting at `start`, skipping CDATA sections (a message may
/// contain the literal end tag). `None` if it is not complete yet.
fn event_end(buf: &[u8], start: usize) -> Option<usize> {
    let mut pos = start + EVENT_START.len();
    loop {
        let end = find(buf, EVENT_END, pos);
        let cdata = find(buf, CDATA_START, pos);
        match (cdata, end) {
            (Some(c), Some(e)) if c < e => {
                pos = find(buf, CDATA_END, c + CDATA_START.len())? + CDATA_END.len();
            }
            (Some(c), None) => {
                pos = find(buf, CDATA_END, c + CDATA_START.len())? + CDATA_END.len();
            }
            (_, Some(e)) => return Some(e + EVENT_END.len()),
            (None, None) => return None,
        }
    }
}

enum Token {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    End(String),
    Text(String),
}

/// A tolerant tokenizer for one event. Malformed input degrades to text, never panics.
fn tokenize(s: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let (text, next) = match after.find("]]>") {
                Some(i) => (&after[..i], &after[i + 3..]),
                None => (after, ""),
            };
            out.push(Token::Text(text.to_owned()));
            rest = next;
        } else if let Some(after) = rest.strip_prefix("</") {
            let (name, next) = match after.find('>') {
                Some(i) => (&after[..i], &after[i + 1..]),
                None => (after, ""),
            };
            out.push(Token::End(name.trim().to_owned()));
            rest = next;
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            rest = rest.find('>').map_or("", |i| &rest[i + 1..]);
        } else if let Some(after) = rest.strip_prefix('<') {
            let (tag, next) = split_tag(after);
            out.push(parse_start_tag(tag));
            rest = next;
        } else {
            let i = rest.find('<').unwrap_or(rest.len());
            out.push(Token::Text(unescape(&rest[..i])));
            rest = &rest[i..];
        }
    }
    out
}

/// Splits `name attr="v" ...>rest` at the closing `>` (outside quotes).
fn split_tag(s: &str) -> (&str, &str) {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return (&s[..i], &s[i + 1..]),
            _ => {}
        }
    }
    (s, "")
}

fn parse_start_tag(tag: &str) -> Token {
    let (tag, self_closing) = match tag.trim_end().strip_suffix('/') {
        Some(t) => (t, true),
        None => (tag, false),
    };
    let name_end = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
    let name = tag[..name_end].to_owned();
    let mut attrs = Vec::new();
    let mut rest = &tag[name_end..];
    loop {
        rest = rest.trim_start();
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_owned();
        let after = rest[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            break;
        };
        let body = &after[1..];
        let Some(close) = body.find(q) else { break };
        attrs.push((key, unescape(&body[..close])));
        rest = &body[close + 1..];
    }
    Token::Start {
        name,
        attrs,
        self_closing,
    }
}

/// Decodes the five XML entities and numeric character references; unknown ones stay as is.
fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let decoded = after.find(';').filter(|e| *e <= 10).and_then(|e| {
            let entity = &after[..e];
            let c = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            }?;
            Some((c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn parse_event(bytes: &[u8]) -> LogLine {
    let text = String::from_utf8_lossy(bytes);
    let mut time = None;
    let mut level = Level::Unknown;
    let mut thread = String::new();
    let mut logger = String::new();
    let mut message = String::new();
    let mut throwable: Option<String> = None;
    // Which child element's text we are collecting.
    let mut current: Option<&'static str> = None;
    for token in tokenize(&text) {
        match token {
            Token::Start {
                name,
                attrs,
                self_closing,
            } => match local_name(&name) {
                "Event" => {
                    for (k, v) in attrs {
                        match k.as_str() {
                            "logger" => logger = v,
                            "thread" => thread = v,
                            "level" => level = Level::parse(&v),
                            "timestamp" => {
                                time = v.trim().parse::<i128>().ok().and_then(|ms| {
                                    OffsetDateTime::from_unix_timestamp_nanos(ms * 1_000_000).ok()
                                });
                            }
                            _ => {}
                        }
                    }
                }
                "Message" if !self_closing => current = Some("message"),
                "Throwable" if !self_closing => {
                    current = Some("throwable");
                    throwable.get_or_insert_with(String::new);
                }
                _ => {}
            },
            Token::End(name) => {
                if matches!(local_name(&name), "Message" | "Throwable") {
                    current = None;
                }
            }
            Token::Text(t) => match current {
                Some("message") => message.push_str(&t),
                Some("throwable") => {
                    if let Some(th) = throwable.as_mut() {
                        th.push_str(&t);
                    }
                }
                _ => {}
            },
        }
    }
    LogLine::Event {
        time: time.unwrap_or_else(OffsetDateTime::now_utc),
        level,
        thread,
        logger,
        message,
        throwable: throwable.filter(|t| !t.trim().is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const SAMPLE: &str = concat!(
        "[LWJGL] some raw line\n",
        "<log4j:Event logger=\"net.minecraft.client.Minecraft\" timestamp=\"1700000000123\" level=\"INFO\" thread=\"Render thread\">\r\n",
        "  <log4j:Message><![CDATA[Setting user: Steve]]></log4j:Message>\r\n",
        "</log4j:Event>\r\n",
        "\r\n",
        "<log4j:Event logger=\"a&amp;b\" timestamp=\"1700000000456\" level=\"ERROR\" thread=\"Worker &quot;1&quot;\">\r\n",
        "  <log4j:Message><![CDATA[contains </log4j:Event> and ]]]]><![CDATA[> and <tags>]]></log4j:Message>\r\n",
        "  <log4j:Throwable><![CDATA[java.lang.RuntimeException: boom\n\tat Foo.bar(Foo.java:1)\n]]></log4j:Throwable>\r\n",
        "</log4j:Event>\r\n",
        "<log4j:Event logger=\"x\" timestamp=\"1700000000789\" level=\"WARN\" thread=\"main\">\r\n",
        "  <log4j:Message>escaped &lt;text&gt; &#233;&#x263A;</log4j:Message>\r\n",
        "</log4j:Event>\r\n",
        "trailing raw ünïcode\n",
    );

    fn expected() -> Vec<LogLine> {
        let t = |ms: i128| OffsetDateTime::from_unix_timestamp_nanos(ms * 1_000_000).unwrap();
        vec![
            LogLine::Raw {
                stream: Stream::Stdout,
                text: "[LWJGL] some raw line".into(),
            },
            LogLine::Event {
                time: t(1_700_000_000_123),
                level: Level::Info,
                thread: "Render thread".into(),
                logger: "net.minecraft.client.Minecraft".into(),
                message: "Setting user: Steve".into(),
                throwable: None,
            },
            LogLine::Event {
                time: t(1_700_000_000_456),
                level: Level::Error,
                thread: "Worker \"1\"".into(),
                logger: "a&b".into(),
                message: "contains </log4j:Event> and ]]> and <tags>".into(),
                throwable: Some(
                    "java.lang.RuntimeException: boom\n\tat Foo.bar(Foo.java:1)\n".into(),
                ),
            },
            LogLine::Event {
                time: t(1_700_000_000_789),
                level: Level::Warn,
                thread: "main".into(),
                logger: "x".into(),
                message: "escaped <text> é☺".into(),
                throwable: None,
            },
            LogLine::Raw {
                stream: Stream::Stdout,
                text: "trailing raw ünïcode".into(),
            },
        ]
    }

    fn parse_in_chunks(input: &[u8], sizes: impl Iterator<Item = usize>) -> Vec<LogLine> {
        let mut p = Log4jParser::new();
        let mut out = Vec::new();
        let mut rest = input;
        let mut sizes = sizes;
        while !rest.is_empty() {
            let n = sizes.next().unwrap_or(rest.len()).clamp(1, rest.len());
            out.extend(p.push(&rest[..n]));
            rest = &rest[n..];
        }
        out.extend(p.finish());
        out
    }

    #[test]
    fn whole_input() {
        assert_eq!(
            parse_in_chunks(SAMPLE.as_bytes(), std::iter::empty()),
            expected()
        );
    }

    #[test]
    fn every_split_point_gives_the_same_events() {
        let bytes = SAMPLE.as_bytes();
        for split in 1..bytes.len() {
            let got = parse_in_chunks(bytes, [split].into_iter());
            assert_eq!(got, expected(), "split at {split}");
        }
    }

    #[test]
    fn byte_by_byte_and_odd_chunks() {
        let bytes = SAMPLE.as_bytes();
        assert_eq!(
            parse_in_chunks(bytes, std::iter::repeat(1)),
            expected(),
            "1-byte reads"
        );
        assert_eq!(
            parse_in_chunks(bytes, [7, 3, 50, 1, 2, 200, 13].into_iter().cycle()),
            expected()
        );
    }

    #[test]
    fn events_are_emitted_as_soon_as_complete() {
        let mut p = Log4jParser::new();
        let event = "<log4j:Event logger=\"l\" timestamp=\"1\" level=\"INFO\" thread=\"t\"><log4j:Message><![CDATA[hi]]></log4j:Message></log4j:Event>";
        assert!(p.push(&event.as_bytes()[..40]).is_empty());
        let got = p.push(&event.as_bytes()[40..]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text(), "hi");
        // A partial raw line waits for its newline.
        assert!(p.push(b"partial").is_empty());
        assert_eq!(p.push(b" line\n")[0].text(), "partial line");
    }

    #[test]
    fn unterminated_input_is_not_lost() {
        let mut p = Log4jParser::new();
        assert!(
            p.push(b"<log4j:Event logger=\"l\" level=\"INFO\"><log4j:Message>cut")
                .is_empty()
        );
        let rest = p.finish();
        assert_eq!(rest.len(), 1);
        assert!(rest[0].text().contains("cut"));
    }

    #[test]
    fn levels_and_display() {
        assert_eq!(Level::parse("warn"), Level::Warn);
        assert_eq!(Level::parse("weird"), Level::Unknown);
        let line = &expected()[2];
        let shown = line.display();
        assert!(
            shown.contains("[Worker \"1\"/ERROR] [a&b]: contains"),
            "{shown}"
        );
        assert!(shown.contains("RuntimeException: boom"));
    }
}
