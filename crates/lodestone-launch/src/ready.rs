//! Recognising that the game window is up and rendering, from its log.

use crate::log4j::LogLine;

/// Log messages that only appear once the game window exists and the client is loading
/// resources (so frames are being drawn):
///
/// * `Sound engine started` — logged by the sound manager in every era (1.7.10's paulscode
///   engine, 1.16.5 and 1.21.x's OpenAL engine) once the window and the first resource load
///   are up;
/// * `Created: <w>x<h>... <name>-atlas` / `textures-atlas` — the texture atlas stitcher, a
///   fallback for machines without an audio device (where the sound engine fails to start).
pub const RENDER_READY_PATTERNS: &[&str] = &["Sound engine started", "Created: "];

/// Whether `line` says the game has reached the point where it renders (see
/// [`RENDER_READY_PATTERNS`]).
pub fn is_render_ready(line: &LogLine) -> bool {
    let text = line.text();
    text.contains("Sound engine started")
        || (text.starts_with("Created: ") && text.contains("atlas"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log4j::Stream;

    fn raw(s: &str) -> LogLine {
        LogLine::Raw {
            stream: Stream::Stdout,
            text: s.into(),
        }
    }

    #[test]
    fn matches_each_era() {
        // 1.21.x / 1.16.5
        assert!(is_render_ready(&raw("Sound engine started")));
        assert!(is_render_ready(&raw(
            "Created: 1024x512x4 minecraft:textures/atlas/blocks.png-atlas"
        )));
        // 1.7.10
        assert!(is_render_ready(&raw("Created: 512x256 textures-atlas")));
        assert!(!is_render_ready(&raw("Setting user: Steve")));
        assert!(!is_render_ready(&raw("Created: 3 recipes")));
    }
}
