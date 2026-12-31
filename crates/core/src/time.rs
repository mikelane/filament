//! One time format everywhere: UTC, like `2026-12-31T15:30:00Z`. The database rejects any other.

use chrono::{DateTime, SecondsFormat, Utc};

/// Clocks differ a little, so a reading from "just now" isn't refused as the future.
const FUTURE_LEEWAY_S: i64 = 300;

pub fn from_millis(millis: u64) -> DateTime<Utc> {
    i64::try_from(millis)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .unwrap_or_default()
}

pub fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Reads a time with any UTC offset. No value means now.
pub fn parse(text: Option<&str>, now: DateTime<Utc>, field: &str) -> Result<String, String> {
    let Some(text) = text else { return Ok(stamp(now)) };
    let at = DateTime::parse_from_rfc3339(text)
        .map_err(|_| format!("{field}: \"{text}\" needs a date, time and UTC offset, like 2026-12-30T12:27:00-08:00"))?
        .with_timezone(&Utc);
    if (at - now).num_seconds() > FUTURE_LEEWAY_S {
        return Err(format!("{field}: {text} is in the future"));
    }
    Ok(stamp(at))
}
