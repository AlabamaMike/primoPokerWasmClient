use wasm_bindgen::JsValue;

use crate::services::tournament_service::Tournament;
use crate::utils::format::chips;

pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

/// "Sat 28 Dec, 14:30" in the browser's time zone.
pub fn local_time(ms: f64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = js_sys::Date::new(&JsValue::from_f64(ms));
    format!(
        "{} {} {}, {:02}:{:02}",
        DAYS[(date.get_day() as usize) % 7],
        date.get_date(),
        MONTHS[(date.get_month() as usize) % 12],
        date.get_hours(),
        date.get_minutes()
    )
}

/// "2 d 3 h", "1 h 05 min", "4 min 09 s", "12 s"; "now" once it has passed.
pub fn countdown(target_ms: f64, now: f64) -> String {
    let seconds = ((target_ms - now) / 1000.0).floor() as i64;
    if seconds <= 0 {
        return "now".to_string();
    }
    let (days, hours, minutes, secs) = (
        seconds / 86_400,
        (seconds % 86_400) / 3600,
        (seconds % 3600) / 60,
        seconds % 60,
    );
    if days > 0 {
        format!("{} d {} h", days, hours)
    } else if hours > 0 {
        format!("{} h {:02} min", hours, minutes)
    } else if minutes > 0 {
        format!("{} min {:02} s", minutes, secs)
    } else {
        format!("{} s", secs)
    }
}

/// "5 min ago" for a past moment.
pub fn time_ago(ms: f64, now: f64) -> String {
    let seconds = ((now - ms) / 1000.0).max(0.0) as i64;
    match seconds {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86_400),
    }
}

/// The value a `datetime-local` input uses for a moment: local
/// `YYYY-MM-DDTHH:MM`.
pub fn datetime_local_value(ms: f64) -> String {
    let date = js_sys::Date::new(&JsValue::from_f64(ms));
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        date.get_full_year(),
        date.get_month() + 1,
        date.get_date(),
        date.get_hours(),
        date.get_minutes()
    )
}

/// Read a `datetime-local` value (local time) as ms since the epoch.
pub fn parse_datetime_local(value: &str) -> Option<f64> {
    if value.len() < 16 {
        return None;
    }
    let number = |range: std::ops::Range<usize>| value.get(range)?.parse::<u32>().ok();
    let (year, month, day, hour, minute) = (
        number(0..4)?,
        number(5..7)?,
        number(8..10)?,
        number(11..13)?,
        number(14..16)?,
    );
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let date = js_sys::Date::new_with_year_month_day_hr_min(year, month as i32 - 1, day as i32, hour as i32, minute as i32);
    let ms = date.get_time();
    ms.is_finite().then_some(ms)
}

/// ISO 8601 in UTC (`...Z`) for the create request.
pub fn iso_utc(ms: f64) -> String {
    js_sys::Date::new(&JsValue::from_f64(ms))
        .to_iso_string()
        .into()
}

/// "50 / 30 / 20%" or "Winner takes all".
pub fn payout_summary(tournament: &Tournament) -> String {
    match tournament.prize_percentages.as_slice() {
        [] | [_] => "Winner takes all".to_string(),
        shares => format!(
            "{}%",
            shares
                .iter()
                .map(|share| format!("{}", share))
                .collect::<Vec<_>>()
                .join(" / ")
        ),
    }
}

/// "1st", "2nd", "3rd", "4th", ...
pub fn ordinal(place: u32) -> String {
    let suffix = match (place % 10, place % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{}", place, suffix)
}

/// When the event starts, for a list row or the facts panel.
pub fn start_text(tournament: &Tournament, now: f64) -> String {
    match tournament.starts_at {
        Some(at) if at > now => format!("{} (in {})", local_time(at), countdown(at, now)),
        Some(at) => local_time(at),
        None => "Starts when full".to_string(),
    }
}

pub fn chips_text(amount: i64) -> String {
    format!("{} chips", chips(amount))
}
