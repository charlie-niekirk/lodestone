//! Game output kept for the Logs tab: one ring buffer of display rows per instance.
//!
//! A separate entity from [`AppModel`](super::AppModel), so streaming output only re-renders
//! the log views, not the whole shell. Rows are single lines (a throwable becomes
//! continuation rows) so the virtual list can use a fixed row height.

use super::InstanceKey;
use gpui_kit::{Context, SharedString};
use lodestone_core::{Level, LogLine, Stream};
use std::collections::{HashMap, VecDeque};

/// Rows kept per instance; the oldest are dropped first.
pub const LOG_CAPACITY: usize = 50_000;

/// One displayed line.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRow {
    /// Monotonic per buffer; survives eviction, so views can keep positions.
    pub seq: u64,
    pub level: Level,
    pub text: SharedString,
    /// A following line of a multi-line event (stack trace).
    pub continuation: bool,
}

/// One instance's rows.
#[derive(Debug, Default)]
pub struct LogBuffer {
    rows: VecDeque<LogRow>,
    next_seq: u64,
    /// Bumped when the buffer is cleared or replaced (positions are void).
    epoch: u64,
    /// Bumped on every change.
    revision: u64,
}

impl LogBuffer {
    pub fn rows(&self) -> &VecDeque<LogRow> {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Sequence number of the oldest row kept.
    pub fn first_seq(&self) -> u64 {
        self.rows.front().map_or(self.next_seq, |r| r.seq)
    }

    /// Sequence number the next row will get.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn get(&self, seq: u64) -> Option<&LogRow> {
        let ix = seq.checked_sub(self.first_seq())?;
        self.rows.get(usize::try_from(ix).ok()?)
    }

    fn push_row(&mut self, level: Level, text: &str, continuation: bool) {
        if self.rows.len() >= LOG_CAPACITY {
            self.rows.pop_front();
        }
        self.rows.push_back(LogRow {
            seq: self.next_seq,
            level,
            text: SharedString::from(text.to_owned()),
            continuation,
        });
        self.next_seq += 1;
    }

    pub fn push(&mut self, line: &LogLine) {
        let level = level_of(line);
        let display = line.display();
        let mut lines = display.lines();
        self.push_row(level, lines.next().unwrap_or(""), false);
        for rest in lines {
            self.push_row(level, rest, true);
        }
        self.revision += 1;
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.epoch += 1;
        self.revision += 1;
    }
}

/// The level a line is shown and filtered at. Raw lines (old versions without a log4j
/// config, JVM output) are sniffed for a `/LEVEL]` tag; untagged stderr counts as a warning.
pub fn level_of(line: &LogLine) -> Level {
    match line {
        LogLine::Event { level, .. } => *level,
        LogLine::Raw { stream, text } => {
            let tagged = [
                ("/FATAL]", Level::Fatal),
                ("/ERROR]", Level::Error),
                ("/SEVERE]", Level::Error),
                ("/WARN]", Level::Warn),
                ("/WARNING]", Level::Warn),
                ("/INFO]", Level::Info),
                ("/DEBUG]", Level::Debug),
                ("/TRACE]", Level::Trace),
                ("[FATAL]", Level::Fatal),
                ("[ERROR]", Level::Error),
                ("[SEVERE]", Level::Error),
                ("[WARN]", Level::Warn),
                ("[WARNING]", Level::Warn),
                ("[INFO]", Level::Info),
            ];
            let head = &text[..text.len().min(160)];
            tagged
                .iter()
                .find(|(tag, _)| head.contains(tag))
                .map(|(_, level)| *level)
                .unwrap_or(match stream {
                    Stream::Stderr => Level::Warn,
                    _ => Level::Info,
                })
        }
    }
}

/// Logs for every instance that has produced output this session.
#[derive(Debug, Default)]
pub struct LogStore {
    buffers: HashMap<InstanceKey, LogBuffer>,
}

impl LogStore {
    pub fn buffer(&self, key: &InstanceKey) -> Option<&LogBuffer> {
        self.buffers.get(key)
    }

    /// Append lines (one notify per batch).
    pub fn append(&mut self, key: &InstanceKey, lines: &[LogLine], cx: &mut Context<Self>) {
        if lines.is_empty() {
            return;
        }
        let buffer = self.buffers.entry(key.clone()).or_default();
        for line in lines {
            buffer.push(line);
        }
        cx.notify();
    }

    /// A new session starts: drop the old output.
    pub fn reset(&mut self, key: &InstanceKey, cx: &mut Context<Self>) {
        self.buffers.entry(key.clone()).or_default().clear();
        cx.notify();
    }

    /// Replace everything with `lines` (resync from the core after missed events).
    pub fn replace(&mut self, key: &InstanceKey, lines: &[LogLine], cx: &mut Context<Self>) {
        let buffer = self.buffers.entry(key.clone()).or_default();
        buffer.clear();
        for line in lines {
            buffer.push(line);
        }
        cx.notify();
    }

    pub fn keys(&self) -> impl Iterator<Item = &InstanceKey> {
        self.buffers.keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(stream: Stream, text: &str) -> LogLine {
        LogLine::Raw {
            stream,
            text: text.into(),
        }
    }

    #[test]
    fn raw_lines_are_sniffed_for_a_level() {
        let cases = [
            (
                raw(Stream::Stdout, "[12:00:01] [main/WARN]: careful"),
                Level::Warn,
            ),
            (
                raw(Stream::Stdout, "[Client thread/ERROR]: boom"),
                Level::Error,
            ),
            (
                raw(Stream::Stdout, "2014-05-14 12:00 [INFO] Setting user"),
                Level::Info,
            ),
            (raw(Stream::Stdout, "plain line"), Level::Info),
            (raw(Stream::Stderr, "OpenJDK warning"), Level::Warn),
        ];
        for (line, want) in cases {
            assert_eq!(level_of(&line), want, "{line:?}");
        }
    }

    #[test]
    fn throwables_become_continuation_rows_and_the_ring_is_bounded() {
        let mut buffer = LogBuffer::default();
        let event = LogLine::Event {
            time: lodestone_core::OffsetDateTime::UNIX_EPOCH,
            level: Level::Error,
            thread: "Render thread".into(),
            logger: "x".into(),
            message: "failed".into(),
            throwable: Some("java.lang.Oops\n\tat a.b(C.java:1)".into()),
        };
        buffer.push(&event);
        assert_eq!(buffer.len(), 3);
        assert!(!buffer.rows()[0].continuation);
        assert!(buffer.rows()[1].continuation && buffer.rows()[2].continuation);
        assert!(buffer.rows().iter().all(|r| r.level == Level::Error));

        for i in 0..LOG_CAPACITY {
            buffer.push(&raw(Stream::Stdout, &format!("line {i}")));
        }
        assert_eq!(buffer.len(), LOG_CAPACITY);
        assert_eq!(buffer.first_seq(), 3);
        assert_eq!(buffer.next_seq(), LOG_CAPACITY as u64 + 3);
        assert_eq!(
            buffer.get(buffer.next_seq() - 1).map(|r| r.text.as_ref()),
            Some(format!("line {}", LOG_CAPACITY - 1).as_str())
        );
        assert!(buffer.get(0).is_none(), "evicted");
    }
}
