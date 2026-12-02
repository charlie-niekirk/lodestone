//! Filesystem-safe instance ids.

use lodestone_types::{Error, InstanceId, Result};

const MAX_LEN: usize = 64;

/// Names Windows refuses as file names (with or without extension).
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Turn a display name into a slug of `[a-z0-9-]`: transliterated to ASCII, lowercased,
/// runs of other characters collapsed to `-`, trimmed, at most 64 characters, never empty
/// and never a Windows reserved device name.
pub fn slugify(name: &str) -> String {
    let ascii = deunicode::deunicode(name);
    let mut out = String::with_capacity(ascii.len());
    for c in ascii.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(MAX_LEN);
    let mut out = out.trim_matches('-').to_owned();
    if out.is_empty() {
        out.push_str("instance");
    }
    if RESERVED.contains(&out.as_str()) {
        out.push_str("-instance");
    }
    out
}

/// Reject ids that could escape `instances/` or are not valid directory names anywhere.
pub(crate) fn validate_id(id: &InstanceId) -> Result<()> {
    let s = id.as_str();
    let bad = s.is_empty()
        || s.len() > 255
        || s.starts_with('.')
        || s.ends_with(['.', ' '])
        || s.contains(['/', '\\', ':', '\0', '*', '?', '"', '<', '>', '|']);
    if bad {
        return Err(Error::NotFound(format!("invalid instance id `{s}`")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_slugs() {
        assert_eq!(slugify("My Pack"), "my-pack");
        assert_eq!(slugify("  --Hello,   World!!  "), "hello-world");
        assert_eq!(slugify("1.21.1 Vanilla+"), "1-21-1-vanilla");
    }

    #[test]
    fn non_ascii_is_transliterated() {
        assert_eq!(slugify("Café Münster"), "cafe-munster");
        assert!(
            slugify("我的世界")
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        );
        assert!(!slugify("我的世界").is_empty());
        assert!(!slugify("🔥🔥").is_empty());
    }

    #[test]
    fn never_empty_reserved_or_long() {
        assert_eq!(slugify("!!!"), "instance");
        assert_eq!(slugify(""), "instance");
        assert_eq!(slugify("CON"), "con-instance");
        assert_eq!(slugify("nul"), "nul-instance");
        let long = slugify(&"a".repeat(500));
        assert_eq!(long.len(), 64);
        assert!(!slugify(&format!("{}-b", "a".repeat(63))).ends_with('-'));
    }

    #[test]
    fn id_validation() {
        for bad in ["", "..", ".hidden", "a/b", "a\\b", "x.", "a:b"] {
            assert!(validate_id(&InstanceId::new(bad)).is_err(), "{bad}");
        }
        for ok in ["my-pack", "My_Pack.2", "a"] {
            assert!(validate_id(&InstanceId::new(ok)).is_ok(), "{ok}");
        }
    }
}
