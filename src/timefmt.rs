//! Times as the views show them, in the local time zone. Empty when a
//! timestamp is unusable (never expected).

use jiff::ZonedDateTime as Zoned;

fn local(at_ms: u64) -> Option<Zoned> {
    let ts = jiff::Timestamp::from_millisecond(i64::try_from(at_ms).ok()?).ok()?;
    Some(ts.to_zoned_datetime(jiff::tz::TimeZone::system()))
}

fn is_today(at: &Zoned) -> bool {
    at.date() == jiff::Timestamp::now().to_zoned_datetime(at.time_zone().clone()).date()
}

/// "14:05": a chat bubble's time.
pub fn clock(at_ms: u64) -> String {
    local(at_ms).map(|at| at.strftime("%H:%M").to_string()).unwrap_or_default()
}

/// "14:05" today, "Nov 24" before: the chat list's time column.
pub fn clock_or_day(at_ms: u64) -> String {
    local(at_ms)
        .map(|at| if is_today(&at) { at.strftime("%H:%M") } else { at.strftime("%b %-d") }.to_string())
        .unwrap_or_default()
}

/// "14:05" today, "Nov 24 14:05" before: a transfer's time.
pub fn clock_with_day(at_ms: u64) -> String {
    local(at_ms)
        .map(|at| if is_today(&at) { at.strftime("%H:%M") } else { at.strftime("%b %-d %H:%M") }.to_string())
        .unwrap_or_default()
}

/// The local calendar date of a timestamp.
pub fn local_date(at_ms: u64) -> Option<jiff::civil::Date> {
    local(at_ms).map(|at| at.date())
}
