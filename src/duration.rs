//! Durations in the config file and in CLI flags, such as `"10s"`, `"750ms"`
//! or `"1h 30m"`.

use std::time::Duration;

use serde::{Deserialize as _, Deserializer, de::Error as _};

/// Parses a duration. Hours are the largest unit, and negative values are
/// rejected.
pub fn parse(raw: &str) -> Result<Duration, jiff::Error> {
    // `jiff` accepts a sign, `Duration::try_from` rejects negative values.
    raw.parse::<jiff::SignedDuration>()
        .and_then(Duration::try_from)
}

/// For `#[serde(with = "crate::duration")]`.
pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Duration, D::Error> {
    let raw = String::deserialize(deserializer)?;
    parse(&raw).map_err(|err| D::Error::custom(format!("invalid duration {raw:?}: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_documented_formats() {
        for (raw, expected) in [
            ("0s", Duration::ZERO),
            ("750ms", Duration::from_millis(750)),
            ("10s", Duration::from_secs(10)),
            ("5m", Duration::from_secs(300)),
            ("5min", Duration::from_secs(300)),
            ("1h", Duration::from_secs(3600)),
            ("1h 30m", Duration::from_secs(5400)),
        ] {
            assert_eq!(parse(raw).unwrap(), expected, "{raw}");
        }
    }

    #[test]
    fn rejects_negative_unitless_and_day_values() {
        for raw in ["-10s", "10", "", "1d", "soon"] {
            assert!(parse(raw).is_err(), "{raw:?} must be rejected");
        }
    }
}
