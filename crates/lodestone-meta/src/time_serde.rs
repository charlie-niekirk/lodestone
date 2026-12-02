//! Lenient timestamp (de)serialisation for version JSONs.
//!
//! Mojang writes RFC 3339 (`2023-06-12T13:25:51+00:00`), but loader profiles do not always:
//! Fabric writes `2023-06-12T13:25:51+0000`. A timestamp we cannot read becomes `None` rather
//! than failing the whole document; nothing in launching depends on these values.

use serde::{Deserialize, Deserializer, Serializer};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;

/// Parses RFC 3339 or the `+0000`-offset variant.
pub(crate) fn parse_lenient(s: &str) -> Option<OffsetDateTime> {
    if let Ok(t) = OffsetDateTime::parse(s, &Rfc3339) {
        return Some(t);
    }
    let compact = format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second][offset_hour sign:mandatory][offset_minute]"
    );
    if let Ok(t) = OffsetDateTime::parse(s, compact) {
        return Some(t);
    }
    let compact_frac = format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond][offset_hour sign:mandatory][offset_minute]"
    );
    OffsetDateTime::parse(s, compact_frac).ok()
}

pub(crate) mod lenient_option {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        value: &Option<OffsetDateTime>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(t) => {
                let s = t.format(&Rfc3339).map_err(serde::ser::Error::custom)?;
                serializer.serialize_some(&s)
            }
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<OffsetDateTime>, D::Error> {
        let raw = Option::<String>::deserialize(deserializer)?;
        Ok(raw.and_then(|s| {
            let parsed = parse_lenient(&s);
            if parsed.is_none() {
                tracing::warn!(value = %s, "unrecognised timestamp in version JSON; ignoring");
            }
            parsed
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mojang_and_fabric_styles() {
        let a = parse_lenient("2023-06-12T13:25:51+00:00").unwrap();
        let b = parse_lenient("2023-06-12T13:25:51+0000").unwrap();
        assert_eq!(a, b);
        assert!(parse_lenient("2023-06-12T13:25:51.123+0000").is_some());
        assert!(parse_lenient("yesterday").is_none());
    }
}
