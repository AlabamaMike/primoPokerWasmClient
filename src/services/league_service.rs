// Club leagues: tournament templates, seasons, their calendar and standings.
//
// Everything is under `/api/clubs/{id}` and needs an active member's token
// (anyone else gets 404 `CLUB_NOT_FOUND`). Writes need an owner or manager
// (403 `CLUB_FORBIDDEN`); the server says who may manage with `canManage`.
//
//   GET  /templates                 { templates: [{ id, created, ..settings }], canManage }
//   POST /templates                 settings -> { id, ..settings }      (immutable afterwards)
//   GET  /seasons?offset=0          { seasons: [..], hasMore, canManage }   newest first, 50 a page
//   POST /seasons                   { league, name, templateId, schedule, scoring } -> season
//   GET  /seasons/{sid}             season with `events`, `standings`, `champion`, `canManage`
//   POST /seasons/{sid}/{action}    {} -> season      pause | resume | sync | finalize | archive
//
// Time: every instant the server returns is UTC milliseconds. A schedule is a
// wall clock (`firstLocal`, no offset) in an IANA time zone. This client never
// works out the dates of a season: the calendar shown is the server's. The
// date arithmetic below only checks a form before it is sent, and the server
// has the last word (`INVALID_LEAGUE_INPUT` names the field).
//
// League points are a score inside the league. They are not chips and have no
// wallet value.
use serde::Deserialize;
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

pub const PAGE_SIZE: usize = 50;
pub const LABEL_MAX: usize = 50;
pub const POINTS_MAX: i64 = 10_000;
pub const PLACES_MAX: usize = 36;
/// The first game, and the end date after it, may be at most this far away.
pub const WINDOW_DAYS: i64 = 366;
/// The server opens a game for registration this many days before it starts.
pub const LEAD_DAYS: i64 = 7;
pub const MAX_TEMPLATES: usize = 100;
pub const MAX_OPEN_SEASONS: usize = 12;

// ---------------------------------------------------------------- wall clocks

/// A wall-clock time without a zone: what a schedule holds, and what an
/// instant looks like in some time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

impl LocalTime {
    /// `YYYY-MM-DDTHH:MM` (seconds allowed and ignored). `None` unless it is a
    /// real calendar date and time.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (date, time) = text.split_once('T')?;
        let mut day = Self::parse_date(date)?;
        let parts: Vec<&str> = time.split(':').collect();
        if !(2..=3).contains(&parts.len()) || parts.iter().any(|part| part.len() != 2 || !part.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        day.hour = parts[0].parse().ok()?;
        day.minute = parts[1].parse().ok()?;
        let seconds: u32 = parts.get(2).map_or(Some(0), |part| part.parse().ok())?;
        (day.hour < 24 && day.minute < 60 && seconds < 60).then_some(day)
    }

    /// `YYYY-MM-DD`, at midnight.
    pub fn parse_date(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.trim().split('-').collect();
        let [year, month, day] = parts.as_slice() else {
            return None;
        };
        if year.len() != 4 || month.len() != 2 || day.len() != 2 || parts.iter().any(|part| !part.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        let (year, month, day): (i64, u32, u32) = (year.parse().ok()?, month.parse().ok()?, day.parse().ok()?);
        ((1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month)).then_some(Self {
            year,
            month,
            day,
            hour: 0,
            minute: 0,
        })
    }

    /// Days since 1970-01-01 of the date part.
    pub fn days(&self) -> i64 {
        let year = if self.month <= 2 { self.year - 1 } else { self.year };
        let era = year.div_euclid(400);
        let year_of_era = year.rem_euclid(400);
        let month = self.month as i64;
        let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + self.day as i64 - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    /// Minutes on the wall clock since 1970-01-01T00:00: for comparing two
    /// wall-clock times of the same zone.
    pub fn minutes(&self) -> i64 {
        self.days() * 1440 + self.hour as i64 * 60 + self.minute as i64
    }

    /// 0 = Sunday.
    pub fn weekday(&self) -> usize {
        (self.days() + 4).rem_euclid(7) as usize
    }

    pub fn weekday_name(&self) -> &'static str {
        WEEKDAYS[self.weekday()]
    }

    /// "Fri 5 Mar 2027".
    pub fn date_words(&self) -> String {
        format!("{} {} {} {}", &self.weekday_name()[..3], self.day, MONTHS[(self.month as usize - 1) % 12], self.year)
    }

    /// "19:30".
    pub fn time_words(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    /// "Fri 5 Mar 2027, 19:30".
    pub fn words(&self) -> String {
        format!("{}, {}", self.date_words(), self.time_words())
    }

    /// `YYYY-MM-DDTHH:MM`, as a schedule's `firstLocal` and a `datetime-local` input use.
    pub fn input_value(&self) -> String {
        format!("{:04}-{:02}-{:02}T{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute)
    }

    /// `YYYY-MM-DD`.
    pub fn date_value(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// "1st", "2nd", "3rd", "4th", "11th", "22nd".
pub fn ordinal(place: usize) -> String {
    let suffix = match (place % 10, place % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{}", place, suffix)
}

// ------------------------------------------------- the browser's time zones

fn date_time_format(zone: Option<&str>) -> Option<js_sys::Object> {
    let intl = js_sys::Reflect::get(&js_sys::global(), &"Intl".into()).ok()?;
    let constructor: js_sys::Function = js_sys::Reflect::get(&intl, &"DateTimeFormat".into()).ok()?.into();
    let options = js_sys::Object::new();
    let set = |key: &str, value: &str| {
        let _ = js_sys::Reflect::set(&options, &key.into(), &value.into());
    };
    if let Some(zone) = zone {
        set("timeZone", zone);
    }
    for key in ["year", "month", "day", "hour", "minute"] {
        set(key, if key == "year" { "numeric" } else { "2-digit" });
    }
    set("hourCycle", "h23");
    let arguments = js_sys::Array::of2(&"en-US".into(), &options);
    // An unknown zone makes the constructor throw: that is the `None`.
    js_sys::Reflect::construct(&constructor, &arguments).ok().map(Into::into)
}

/// What the clock shows in `zone` at the instant `ms` (UTC milliseconds).
/// `None` when the browser does not know the zone.
pub fn zone_time(ms: f64, zone: &str) -> Option<LocalTime> {
    let format = date_time_format(Some(zone))?;
    let to_parts: js_sys::Function = js_sys::Reflect::get(&format, &"formatToParts".into()).ok()?.into();
    let parts: js_sys::Array = to_parts.call1(&format, &wasm_bindgen::JsValue::from_f64(ms)).ok()?.into();
    let mut time = LocalTime { year: 0, month: 0, day: 0, hour: 0, minute: 0 };
    for part in parts.iter() {
        let text = |key: &str| js_sys::Reflect::get(&part, &key.into()).ok().and_then(|value| value.as_string());
        let (Some(kind), Some(value)) = (text("type"), text("value")) else {
            continue;
        };
        let Ok(number) = value.parse::<i64>() else {
            continue;
        };
        match kind.as_str() {
            "year" => time.year = number,
            "month" => time.month = number as u32,
            "day" => time.day = number as u32,
            "hour" => time.hour = (number % 24) as u32,
            "minute" => time.minute = number as u32,
            _ => {}
        }
    }
    (time.month >= 1 && time.day >= 1).then_some(time)
}

/// True when the browser can tell the time in this IANA zone.
pub fn zone_known(zone: &str) -> bool {
    !zone.trim().is_empty() && date_time_format(Some(zone.trim())).is_some()
}

/// The viewer's own time zone ("Europe/Berlin"), "UTC" when the browser will not say.
pub fn browser_zone() -> String {
    date_time_format(None)
        .and_then(|format| {
            let resolved: js_sys::Function = js_sys::Reflect::get(&format, &"resolvedOptions".into()).ok()?.into();
            let options = resolved.call0(&format).ok()?;
            js_sys::Reflect::get(&options, &"timeZone".into()).ok()?.as_string()
        })
        .filter(|zone| !zone.is_empty())
        .unwrap_or_else(|| "UTC".to_string())
}

/// The IANA zones the browser knows, for the picker. Empty on a browser
/// without `Intl.supportedValuesOf` (the field is then free text).
pub fn zone_names() -> Vec<String> {
    let list = || {
        let intl = js_sys::Reflect::get(&js_sys::global(), &"Intl".into()).ok()?;
        let supported: js_sys::Function = js_sys::Reflect::get(&intl, &"supportedValuesOf".into()).ok()?.dyn_into_function()?;
        let zones: js_sys::Array = supported.call1(&intl, &"timeZone".into()).ok()?.into();
        Some(zones.iter().filter_map(|zone| zone.as_string()).collect::<Vec<_>>())
    };
    list().unwrap_or_default()
}

trait IntoFunction {
    fn dyn_into_function(self) -> Option<js_sys::Function>;
}

impl IntoFunction for wasm_bindgen::JsValue {
    fn dyn_into_function(self) -> Option<js_sys::Function> {
        self.is_function().then(|| self.into())
    }
}

// ----------------------------------------------------------------- templates

fn count<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().map(|value| value as i64)).unwrap_or(0),
        Value::String(text) => text.trim().parse().unwrap_or(0),
        _ => 0,
    })
}

fn instant<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_f64().filter(|ms| *ms > 0.0),
        _ => None,
    })
}

/// A club's tournament template: the settings every game of a season uses.
/// Templates cannot be edited or deleted.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "instant")]
    pub created: Option<f64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub game_type: String,
    #[serde(default)]
    pub betting_structure: String,
    #[serde(default, deserialize_with = "count")]
    pub buy_in: i64,
    #[serde(default, deserialize_with = "count")]
    pub max_players: i64,
    #[serde(default, deserialize_with = "count")]
    pub seats_per_table: i64,
    #[serde(default, deserialize_with = "count")]
    pub min_players: i64,
    #[serde(default)]
    pub prize_percentages: Vec<i64>,
    #[serde(default, deserialize_with = "count")]
    pub big_blind: i64,
    #[serde(default, deserialize_with = "count")]
    pub hands_per_level: i64,
    #[serde(default, deserialize_with = "count")]
    pub time_bank: i64,
}

impl Template {
    pub fn game_words(&self) -> String {
        let game = if self.game_type == "omaha" { "Omaha" } else { "Texas Hold'em" };
        let betting = if self.betting_structure == "pot_limit" { "Pot-limit" } else { "No-limit" };
        format!("{} {}", betting, game)
    }

    /// "60 / 30 / 10%" or "Winner takes all".
    pub fn prize_words(&self) -> String {
        match self.prize_percentages.as_slice() {
            [] | [_] => "Winner takes all".to_string(),
            shares => format!("{}%", shares.iter().map(i64::to_string).collect::<Vec<_>>().join(" / ")),
        }
    }
}

/// What the template form holds, as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateDraft {
    pub name: String,
    pub game_type: String,
    pub betting_structure: String,
    pub buy_in: String,
    pub max_players: String,
    pub seats_per_table: String,
    pub min_players: String,
    pub prizes: String,
    pub big_blind: String,
    pub hands_per_level: String,
    pub time_bank: String,
}

impl Default for TemplateDraft {
    /// The server's own defaults, with a nine-handed table.
    fn default() -> Self {
        Self {
            name: String::new(),
            game_type: "texas_holdem".to_string(),
            betting_structure: "no_limit".to_string(),
            buy_in: "100".to_string(),
            max_players: "9".to_string(),
            seats_per_table: "9".to_string(),
            min_players: "2".to_string(),
            prizes: "100".to_string(),
            big_blind: "2".to_string(),
            hands_per_level: "5".to_string(),
            time_bank: "30".to_string(),
        }
    }
}

fn whole(text: &str) -> Option<i64> {
    let cleaned = text.trim().replace(',', "");
    (!cleaned.is_empty() && cleaned.len() <= 9 && cleaned.bytes().all(|b| b.is_ascii_digit()))
        .then(|| cleaned.parse().ok())
        .flatten()
}

/// "10, 6, 3" (commas, slashes or spaces; a trailing % is allowed) as whole numbers.
pub fn parse_list(text: &str) -> Option<Vec<i64>> {
    let parts: Vec<&str> = text
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .map(|part| part.trim().trim_end_matches('%'))
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts.iter().map(|part| whole(part)).collect()
}

/// A field of one of the league forms, named as the server names it in
/// `INVALID_LEAGUE_INPUT` (`error.field`).
pub type FieldErrors = Vec<(&'static str, String)>;

fn between(errors: &mut FieldErrors, field: &'static str, text: &str, low: i64, high: i64, what: &str) -> Option<i64> {
    match whole(text) {
        Some(value) if (low..=high).contains(&value) => Some(value),
        _ => {
            errors.push((field, format!("{} must be a whole number from {} to {}", what, group(low), group(high))));
            None
        }
    }
}

fn label(errors: &mut FieldErrors, field: &'static str, text: &str, what: &str) {
    match text.trim().chars().count() {
        0 => errors.push((field, format!("Enter {}", what))),
        length if length > LABEL_MAX => errors.push((field, format!("Use at most {} characters", LABEL_MAX))),
        _ => {}
    }
}

/// 12,500.
pub fn group(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    if value < 0 {
        text.insert(0, '-');
    }
    text
}

impl TemplateDraft {
    /// What the server would refuse, by field. Empty when the form can be sent.
    pub fn problems(&self) -> FieldErrors {
        let mut errors = FieldErrors::new();
        label(&mut errors, "name", &self.name, "a name for the template");
        let buy_in = between(&mut errors, "buyIn", &self.buy_in, 10, 50_000, "The buy-in");
        let seats = between(&mut errors, "seatsPerTable", &self.seats_per_table, 3, 9, "Seats per table");
        let max = between(&mut errors, "maxPlayers", &self.max_players, 2, 36, "The largest field");
        let min = between(&mut errors, "minPlayers", &self.min_players, 2, 36, "Players needed to start");
        if let (Some(max), Some(seats)) = (max, seats) {
            if max > 4 * seats {
                errors.push(("maxPlayers", format!("At most 4 tables: with {} seats a table the field can be {} at most", seats, 4 * seats)));
            }
        }
        if let (Some(max), Some(min)) = (max, min) {
            if min > max {
                errors.push(("minPlayers", "This cannot be more than the largest field".to_string()));
            }
        }
        match whole(&self.big_blind) {
            Some(blind) if blind >= 2 && buy_in.map_or(true, |buy_in| blind <= buy_in) => {}
            Some(blind) if blind >= 2 => errors.push(("bigBlind", "The first big blind cannot be more than the buy-in".to_string())),
            _ => errors.push(("bigBlind", "The first big blind must be a whole number, 2 or more".to_string())),
        }
        between(&mut errors, "handsPerLevel", &self.hands_per_level, 1, 100, "Hands per blind level");
        between(&mut errors, "timeBank", &self.time_bank, 5, 120, "Seconds to act");
        match parse_list(&self.prizes) {
            None => errors.push(("prizePercentages", "List the prize shares as whole percentages, for example 60, 30, 10".to_string())),
            Some(shares) => {
                let total: i64 = shares.iter().sum();
                if shares.iter().any(|share| !(1..=100).contains(share)) {
                    errors.push(("prizePercentages", "Every prize must be from 1 to 100%".to_string()));
                } else if shares.windows(2).any(|pair| pair[1] > pair[0]) {
                    errors.push(("prizePercentages", "List the prizes from largest to smallest".to_string()));
                } else if total != 100 {
                    errors.push(("prizePercentages", format!("The prizes add up to {}%; they must total 100%", total)));
                } else if min.is_some_and(|min| shares.len() as i64 > min) {
                    errors.push((
                        "prizePercentages",
                        format!("{} prizes are paid, so at least {} players must be needed to start", shares.len(), shares.len()),
                    ));
                }
            }
        }
        errors
    }

    /// The request body. `None` while the form has problems.
    pub fn body(&self) -> Option<Value> {
        if !self.problems().is_empty() {
            return None;
        }
        Some(json!({
            "name": self.name.trim(),
            "gameType": self.game_type,
            "bettingStructure": self.betting_structure,
            "buyIn": whole(&self.buy_in)?,
            "maxPlayers": whole(&self.max_players)?,
            "seatsPerTable": whole(&self.seats_per_table)?,
            "minPlayers": whole(&self.min_players)?,
            "prizePercentages": parse_list(&self.prizes)?,
            "bigBlind": whole(&self.big_blind)?,
            "handsPerLevel": whole(&self.hands_per_level)?,
            "timeBank": whole(&self.time_bank)?,
        }))
    }
}

// ------------------------------------------------------------------- seasons

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    /// `weekly`, `biweekly` (every 14 days) or `monthly`.
    #[serde(default)]
    pub frequency: String,
    /// IANA zone the wall clock is in.
    #[serde(default)]
    pub time_zone: String,
    /// The first game's wall clock, `YYYY-MM-DDTHH:MM`.
    #[serde(default)]
    pub first_local: String,
    /// Last day (inclusive) a game may start on, `YYYY-MM-DD`.
    #[serde(default)]
    pub ends_on: String,
}

pub fn frequency_label(frequency: &str) -> String {
    match frequency {
        "weekly" => "Every week".to_string(),
        "biweekly" => "Every two weeks".to_string(),
        "monthly" => "Every month".to_string(),
        other => other.to_string(),
    }
}

impl Schedule {
    /// "Every week on Friday at 19:30, America/Chicago time, from Fri 5 Mar
    /// 2027 until Fri 30 Apr 2027". The rule as the organiser set it; the
    /// actual dates are the calendar the server sends.
    pub fn words(&self) -> String {
        let Some(first) = LocalTime::parse(&self.first_local) else {
            return format!("{}, {} time", frequency_label(&self.frequency), self.time_zone);
        };
        let rhythm = match self.frequency.as_str() {
            "weekly" => format!("Every week on {}", first.weekday_name()),
            "biweekly" => format!("Every two weeks on {}", first.weekday_name()),
            "monthly" if first.day > 28 => {
                format!("Every month on the {} (the last day of a shorter month)", ordinal(first.day as usize))
            }
            "monthly" => format!("Every month on the {}", ordinal(first.day as usize)),
            other => other.to_string(),
        };
        let until = LocalTime::parse_date(&self.ends_on).map_or_else(|| self.ends_on.clone(), |end| end.date_words());
        format!(
            "{} at {}, {} time, from {} until {}",
            rhythm,
            first.time_words(),
            self.time_zone,
            first.date_words(),
            until
        )
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scoring {
    #[serde(default, deserialize_with = "count")]
    pub participation: i64,
    #[serde(default)]
    pub by_place: Vec<i64>,
    #[serde(default, deserialize_with = "count")]
    pub per_opponent_beaten: i64,
}

impl Default for Scoring {
    /// The server's defaults: 1 for taking part, 10 / 6 / 3 for the top three.
    fn default() -> Self {
        Self { participation: 1, by_place: vec![10, 6, 3], per_opponent_beaten: 0 }
    }
}

fn points(value: i64) -> String {
    format!("{} point{}", group(value), if value == 1 { "" } else { "s" })
}

impl Scoring {
    /// The rules in sentences, one per line.
    pub fn words(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(if self.participation > 0 {
            format!("{} for playing a game.", points(self.participation))
        } else {
            "No points just for playing.".to_string()
        });
        let paid: Vec<(usize, i64)> = self.by_place.iter().copied().enumerate().filter(|(_, value)| *value > 0).collect();
        if paid.is_empty() {
            lines.push("No extra points for the finishing place.".to_string());
        } else {
            let places = paid
                .iter()
                .map(|(index, value)| format!("{} for {}", points(*value), ordinal(index + 1)))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("Place bonus: {}. Players who tie for a place get the same bonus.", places));
        }
        if self.per_opponent_beaten > 0 {
            lines.push(format!("{} for every opponent who finishes lower.", points(self.per_opponent_beaten)));
        }
        lines.push("Cancelled and missed games score nothing. Points are a league score only: they are not chips and cannot be cashed.".to_string());
        lines
    }
}

/// One player's result in one finished game of the calendar.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameResult {
    #[serde(default)]
    pub player_id: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, deserialize_with = "count")]
    pub place: i64,
    /// Chips won in the game (the tournament's prize, paid to the wallet).
    #[serde(default, deserialize_with = "count")]
    pub prize: i64,
    #[serde(default, deserialize_with = "count")]
    pub participation: i64,
    #[serde(default, deserialize_with = "count")]
    pub place_points: i64,
    #[serde(default, deserialize_with = "count")]
    pub performance: i64,
    #[serde(default, deserialize_with = "count")]
    pub points: i64,
}

/// One game of a season's calendar.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEvent {
    /// The stable key of the occurrence.
    #[serde(default)]
    pub event_id: String,
    /// Set once the server has opened the game (up to seven days ahead).
    #[serde(default)]
    pub tournament_id: Option<String>,
    #[serde(default, deserialize_with = "instant")]
    pub starts_at: Option<f64>,
    #[serde(default, deserialize_with = "instant")]
    pub registration_closes_at: Option<f64>,
    /// scheduled | paused | retrying | missed | cancelled before the game is
    /// opened; then the tournament's own status.
    #[serde(default)]
    pub status: String,
    #[serde(default, deserialize_with = "count")]
    pub registered: i64,
    #[serde(default)]
    pub registration_paused: bool,
    #[serde(default)]
    pub results: Vec<GameResult>,
}

impl CalendarEvent {
    pub fn tournament(&self) -> Option<&str> {
        self.tournament_id.as_deref().filter(|id| !id.is_empty())
    }

    /// (css class, short label, what it means).
    pub fn state(&self) -> (&'static str, String, &'static str) {
        match self.status.as_str() {
            "scheduled" => ("scheduled", "Scheduled".to_string(), "The server opens it for registration up to 7 days before the start."),
            "paused" => ("paused", "On hold".to_string(), "The season is paused, so this game will not be opened until it is resumed."),
            "retrying" => ("retrying", "Retrying".to_string(), "The server could not open this game yet (the club may have no free room) and keeps trying."),
            "missed" => ("missed", "Missed".to_string(), "The game was never opened before its start time. It scores nothing."),
            "cancelled" => ("cancelled", "Cancelled".to_string(), "This game will not be played. It scores nothing."),
            "registering" if self.registration_paused => ("registering", "Registration paused".to_string(), "The organiser has paused registration for this game."),
            "registering" => ("registering", "Open for registration".to_string(), "Register on the tournament page."),
            "running" | "settling" => ("running", "In play".to_string(), "The game is being played."),
            "completed" => ("completed", "Finished".to_string(), "The game is over and its points are counted."),
            other => ("other", other.to_string(), ""),
        }
    }
}

/// One row of a season's standings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Standing {
    #[serde(default)]
    pub player_id: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, deserialize_with = "count")]
    pub rank: i64,
    #[serde(default, deserialize_with = "count")]
    pub played: i64,
    #[serde(default, deserialize_with = "count")]
    pub wins: i64,
    /// League points (not chips).
    #[serde(default, deserialize_with = "count")]
    pub points: i64,
    /// Chips won in the season's games.
    #[serde(default, deserialize_with = "count")]
    pub prizes: i64,
}

impl Standing {
    pub fn name(&self) -> String {
        self.username.clone().filter(|name| !name.is_empty()).unwrap_or_else(|| "A player".to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeasonAction {
    Pause,
    Resume,
    Sync,
    Finalize,
    Archive,
}

impl SeasonAction {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Sync => "sync",
            Self::Finalize => "finalize",
            Self::Archive => "archive",
        }
    }

    /// Finalize and archive cannot be undone and are confirmed first.
    pub fn needs_confirmation(self) -> bool {
        matches!(self, Self::Finalize | Self::Archive)
    }

    pub fn done_text(self) -> &'static str {
        match self {
            Self::Pause => "The season is paused. No new game will be opened until you resume it; games already open carry on.",
            Self::Resume => "The season is running again. Games whose start time passed while it was paused are skipped.",
            Self::Sync => "The server checked the calendar just now.",
            Self::Finalize => "The season is final: the standings are frozen and the dates not yet opened are cancelled.",
            Self::Archive => "The season is archived. It stays readable under past seasons.",
        }
    }
}

/// A season of a league. From the list it has no `events` or `standings`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Season {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub league: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub template_id: String,
    /// active | paused | finalized | archived
    #[serde(default)]
    pub status: String,
    #[serde(default, deserialize_with = "instant")]
    pub starts: Option<f64>,
    #[serde(default, deserialize_with = "instant")]
    pub ends: Option<f64>,
    #[serde(default, deserialize_with = "instant")]
    pub created: Option<f64>,
    #[serde(default, deserialize_with = "instant")]
    pub finalized: Option<f64>,
    #[serde(default)]
    pub schedule: Schedule,
    #[serde(default)]
    pub scoring: Scoring,
    /// The first row of the frozen standings; null until finalized, and when
    /// nobody scored.
    #[serde(default)]
    pub champion: Option<Standing>,
    #[serde(default)]
    pub events: Vec<CalendarEvent>,
    #[serde(default)]
    pub standings: Vec<Standing>,
    /// The server's word on whether this player may manage the season.
    #[serde(default)]
    pub can_manage: bool,
}

impl Season {
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
    pub fn is_paused(&self) -> bool {
        self.status == "paused"
    }
    pub fn is_finalized(&self) -> bool {
        self.status == "finalized"
    }
    pub fn is_archived(&self) -> bool {
        self.status == "archived"
    }
    /// Active or paused: counts toward the club's 12 open seasons.
    pub fn is_open(&self) -> bool {
        self.is_active() || self.is_paused()
    }

    pub fn status_label(&self) -> String {
        match self.status.as_str() {
            "active" => "Active".to_string(),
            "paused" => "Paused".to_string(),
            "finalized" => "Final".to_string(),
            "archived" => "Archived".to_string(),
            other => other.to_string(),
        }
    }

    /// The controls the server would accept in this state.
    pub fn actions(&self) -> Vec<SeasonAction> {
        match self.status.as_str() {
            "active" => vec![SeasonAction::Sync, SeasonAction::Pause, SeasonAction::Finalize],
            "paused" => vec![SeasonAction::Resume, SeasonAction::Finalize],
            "finalized" => vec![SeasonAction::Archive],
            _ => Vec::new(),
        }
    }

    /// Games that are open (registering or in play): they must finish or be
    /// cancelled before the season can be finalized.
    pub fn unsettled_games(&self) -> usize {
        self.events
            .iter()
            .filter(|event| matches!(event.status.as_str(), "registering" | "running" | "settling"))
            .count()
    }

    /// Dates the server has not opened yet: finalizing cancels them.
    pub fn unopened_games(&self) -> usize {
        self.events
            .iter()
            .filter(|event| event.tournament().is_none() && matches!(event.status.as_str(), "scheduled" | "paused" | "retrying"))
            .count()
    }
}

/// What the season form holds, as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct SeasonDraft {
    pub league: String,
    pub name: String,
    pub template_id: String,
    pub first_local: String,
    pub ends_on: String,
    pub frequency: String,
    pub time_zone: String,
    pub participation: String,
    pub by_place: String,
    pub per_opponent: String,
}

impl SeasonDraft {
    pub fn new(time_zone: String) -> Self {
        let scoring = Scoring::default();
        Self {
            league: String::new(),
            name: String::new(),
            template_id: String::new(),
            first_local: String::new(),
            ends_on: String::new(),
            frequency: "weekly".to_string(),
            time_zone,
            participation: scoring.participation.to_string(),
            by_place: scoring.by_place.iter().map(i64::to_string).collect::<Vec<_>>().join(", "),
            per_opponent: scoring.per_opponent_beaten.to_string(),
        }
    }

    /// What the server would refuse, by its own field names. `now_there` is
    /// the wall clock in the form's time zone right now (`None` when the
    /// browser does not know the zone: `zone_ok` is then false).
    pub fn problems(&self, now_there: Option<LocalTime>, zone_ok: bool) -> FieldErrors {
        let mut errors = FieldErrors::new();
        label(&mut errors, "league", &self.league, "the league's name");
        label(&mut errors, "name", &self.name, "a name for the season");
        if self.template_id.trim().is_empty() {
            errors.push(("templateId", "Choose the template the games use".to_string()));
        }
        if self.time_zone.trim().is_empty() {
            errors.push(("schedule.timeZone", "Enter a time zone, for example Europe/London".to_string()));
        } else if !zone_ok {
            errors.push(("schedule.timeZone", "This is not a time zone the browser knows. Use a name like America/Chicago".to_string()));
        }
        if !matches!(self.frequency.as_str(), "weekly" | "biweekly" | "monthly") {
            errors.push(("schedule.frequency", "Choose how often the games are played".to_string()));
        }
        let first = LocalTime::parse(&self.first_local);
        match (first, now_there) {
            (None, _) => errors.push(("schedule.firstLocal", "Enter the date and time of the first game".to_string())),
            (Some(first), Some(now)) if first.minutes() <= now.minutes() => errors.push((
                "schedule.firstLocal",
                format!("The first game must be in the future (it is {} there now)", now.words()),
            )),
            (Some(first), Some(now)) if first.minutes() - now.minutes() > WINDOW_DAYS * 1440 => {
                errors.push(("schedule.firstLocal", format!("The first game must be within the next {} days", WINDOW_DAYS)))
            }
            _ => {}
        }
        match (LocalTime::parse_date(&self.ends_on), first) {
            (None, _) => errors.push(("schedule.endsOn", "Enter the last day of the season".to_string())),
            (Some(end), Some(first)) if end.days() < first.days() => {
                errors.push(("schedule.endsOn", "The season cannot end before its first game".to_string()))
            }
            // The server measures from the first game's clock time to the
            // start of the last day.
            (Some(end), Some(first)) if end.days() * 1440 - first.minutes() > WINDOW_DAYS * 1440 => errors.push((
                "schedule.endsOn",
                format!("The season can end at most {} days after its first game", WINDOW_DAYS),
            )),
            _ => {}
        }
        between(&mut errors, "scoring.participation", &self.participation, 0, POINTS_MAX, "Points for playing");
        between(&mut errors, "scoring.perOpponentBeaten", &self.per_opponent, 0, POINTS_MAX, "Points per opponent");
        match parse_list(&self.by_place) {
            None => errors.push(("scoring.byPlace", "List the points for 1st, 2nd, 3rd…, for example 10, 6, 3".to_string())),
            Some(list) if list.len() > PLACES_MAX => {
                errors.push(("scoring.byPlace", format!("At most {} places can have a bonus", PLACES_MAX)))
            }
            Some(list) if list.iter().any(|value| !(0..=POINTS_MAX).contains(value)) => {
                errors.push(("scoring.byPlace", format!("Every bonus must be from 0 to {}", group(POINTS_MAX))))
            }
            _ => {}
        }
        errors
    }

    pub fn scoring(&self) -> Option<Scoring> {
        Some(Scoring {
            participation: whole(&self.participation)?,
            by_place: parse_list(&self.by_place)?,
            per_opponent_beaten: whole(&self.per_opponent)?,
        })
    }

    /// The request body: the wall clock goes as typed, with its zone; no
    /// instant is computed here.
    pub fn body(&self) -> Option<Value> {
        let scoring = self.scoring()?;
        let first = LocalTime::parse(&self.first_local)?;
        let end = LocalTime::parse_date(&self.ends_on)?;
        Some(json!({
            "league": self.league.trim(),
            "name": self.name.trim(),
            "templateId": self.template_id.trim(),
            "schedule": {
                "firstLocal": first.input_value(),
                "endsOn": end.date_value(),
                "frequency": self.frequency,
                "timeZone": self.time_zone.trim(),
            },
            "scoring": {
                "participation": scoring.participation,
                "byPlace": scoring.by_place,
                "perOpponentBeaten": scoring.per_opponent_beaten,
            },
        }))
    }
}

/// The form field a server `error.field` belongs under. The server names the
/// first failing path: "schedule" alone means the dates or zone as a whole.
pub fn form_field(server_field: &str) -> &'static str {
    match server_field {
        "league" => "league",
        "name" => "name",
        "templateId" => "templateId",
        "schedule.firstLocal" => "schedule.firstLocal",
        "schedule.endsOn" => "schedule.endsOn",
        "schedule.frequency" => "schedule.frequency",
        "schedule.timeZone" => "schedule.timeZone",
        "schedule" => "schedule",
        "scoring.participation" => "scoring.participation",
        "scoring.perOpponentBeaten" => "scoring.perOpponentBeaten",
        field if field.starts_with("scoring") => "scoring.byPlace",
        "buyIn" => "buyIn",
        "maxPlayers" => "maxPlayers",
        "seatsPerTable" => "seatsPerTable",
        "minPlayers" => "minPlayers",
        "prizePercentages" => "prizePercentages",
        "bigBlind" => "bigBlind",
        "handsPerLevel" => "handsPerLevel",
        "timeBank" => "timeBank",
        "gameType" | "bettingStructure" => "game",
        _ => "form",
    }
}

/// What to say under a field the server refused.
pub fn server_field_text(server_field: &str) -> String {
    match server_field {
        "schedule" => "The server did not accept these dates. Check that the time zone exists, the first game is a real date and time, and the season ends on or after the first game and at most 366 days after it.".to_string(),
        "schedule.firstLocal" => "The server says the first game must be in the future and within the next 366 days.".to_string(),
        "schedule.timeZone" => "The server does not know this time zone.".to_string(),
        "schedule.endsOn" => "The server did not accept the last day: it must be a real date, on or after the first game and at most 366 days after it.".to_string(),
        "template" | "season" | "form" => "The server did not accept the form. Check every field.".to_string(),
        _ => "The server did not accept this value.".to_string(),
    }
}

// ----------------------------------------------------------------------- API

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TemplateList {
    pub templates: Vec<Template>,
    pub can_manage: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SeasonPage {
    pub seasons: Vec<Season>,
    pub has_more: bool,
    pub can_manage: bool,
}

pub fn templates_from(data: &Value) -> TemplateList {
    TemplateList {
        templates: data
            .get("templates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| serde_json::from_value::<Template>(entry.clone()).ok())
            .filter(|template| !template.id.is_empty())
            .collect(),
        can_manage: data.get("canManage").and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn seasons_from(data: &Value) -> SeasonPage {
    SeasonPage {
        seasons: data
            .get("seasons")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| serde_json::from_value::<Season>(entry.clone()).ok())
            .filter(|season| !season.id.is_empty())
            .collect(),
        has_more: data.get("hasMore").and_then(Value::as_bool).unwrap_or(false),
        can_manage: data.get("canManage").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn club_path(club_id: &str, rest: &str) -> String {
    let encoded: String = js_sys::encode_uri_component(club_id.trim()).into();
    format!("/api/clubs/{}{}", encoded, rest)
}

pub async fn templates(club_id: &str) -> Result<TemplateList, PokerError> {
    let data: Value = api::get(&club_path(club_id, "/templates"), Auth::Bearer).await?;
    Ok(templates_from(&data))
}

pub async fn create_template(club_id: &str, body: &Value) -> Result<Template, PokerError> {
    api::post(&club_path(club_id, "/templates"), body, Auth::Bearer).await
}

pub async fn seasons(club_id: &str, offset: usize) -> Result<SeasonPage, PokerError> {
    let data: Value = api::get(&club_path(club_id, &format!("/seasons?offset={}", offset)), Auth::Bearer).await?;
    Ok(seasons_from(&data))
}

pub async fn season(club_id: &str, season_id: &str) -> Result<Season, PokerError> {
    let encoded: String = js_sys::encode_uri_component(season_id.trim()).into();
    api::get(&club_path(club_id, &format!("/seasons/{}", encoded)), Auth::Bearer).await
}

pub async fn create_season(club_id: &str, body: &Value) -> Result<Season, PokerError> {
    api::post(&club_path(club_id, "/seasons"), body, Auth::Bearer).await
}

pub async fn act(club_id: &str, season_id: &str, action: SeasonAction) -> Result<Season, PokerError> {
    let encoded: String = js_sys::encode_uri_component(season_id.trim()).into();
    api::post(&club_path(club_id, &format!("/seasons/{}/{}", encoded, action.wire())), &json!({}), Auth::Bearer).await
}

/// The season with this league and name, if the club has one: asked after a
/// create whose answer never arrived, before offering to send it again.
pub async fn find_season(club_id: &str, league: &str, name: &str) -> Result<Option<Season>, PokerError> {
    let mut offset = 0;
    // Newest first, so a season just created is on the first page.
    for _ in 0..4 {
        let page = seasons(club_id, offset).await?;
        if let Some(found) = page.seasons.iter().find(|season| same_label(&season.league, league) && same_label(&season.name, name)) {
            return Ok(Some(found.clone()));
        }
        if !page.has_more {
            break;
        }
        offset += PAGE_SIZE;
    }
    Ok(None)
}

pub fn same_label(a: &str, b: &str) -> bool {
    a.trim() == b.trim()
}

/// True when no answer arrived (as opposed to the server refusing).
pub fn no_answer(error: &PokerError) -> bool {
    matches!(error, PokerError::NetworkError(_))
}

/// What a refusal means for the player. `None`: not a league refusal (use
/// the club wording).
pub fn refusal_text(code: Option<&str>, action: Option<SeasonAction>) -> Option<String> {
    Some(match (code?, action) {
        ("SEASON_NOT_FOUND", _) => "This season is not available. It may belong to another club, or you are no longer a member.".to_string(),
        ("CLUB_FORBIDDEN", _) => "Only the club's owner and managers can do that. Your role may have changed.".to_string(),
        ("TEMPLATE_CONFLICT", _) => format!(
            "The club already has a template with this name, or it has reached {} templates. Templates cannot be changed: choose a new name for revised settings.",
            MAX_TEMPLATES
        ),
        ("SEASON_CONFLICT", Some(SeasonAction::Finalize)) => "The season cannot be made final yet: every game that has been opened must be finished or cancelled first. Cancel an open game on its tournament page, or wait for it to end.".to_string(),
        ("SEASON_CONFLICT", Some(SeasonAction::Archive)) => "Only a final season can be archived.".to_string(),
        ("SEASON_CONFLICT", Some(SeasonAction::Sync)) => "Only an active season can be checked. Resume it first.".to_string(),
        ("SEASON_CONFLICT", Some(_)) => "The season was changed in the meantime, so that no longer applies. It has been read again.".to_string(),
        ("SEASON_CONFLICT", None) => "The server could not create the season.".to_string(),
        ("INVALID_LEAGUE_INPUT", _) => "The server did not accept that. Check the marked field.".to_string(),
        _ => return None,
    })
}

/// What `error.reason` of a 409 `SEASON_CONFLICT` means for the player.
/// `None` for a reason this client does not know: show the server's message.
pub fn reason_text(reason: &str) -> Option<String> {
    Some(match reason {
        "TEMPLATE_MISSING" => "The chosen template is not one of this club's templates. Choose another.".to_string(),
        "NAME_TAKEN" => "This league already has a season with this name. Names stay taken after a season is final or archived: choose another name.".to_string(),
        "OVERLAP" => "The dates overlap an active or paused season of the same league. Move the dates, or finalize that season first: a final or archived season frees its dates.".to_string(),
        "SEASON_LIMIT" => format!("The club already has {} active or paused seasons, which is the limit. Finalize one first.", MAX_OPEN_SEASONS),
        "INVALID_TRANSITION" => "The season is not in a state that allows this any more. It has been read again: choose from the actions shown now.".to_string(),
        "OPEN_GAMES" => "The season cannot be made final yet: every game that has been opened must be finished or cancelled first. Cancel an open game on its tournament page, or wait for it to end.".to_string(),
        "STATE_CHANGED" => "The season changed while this was being sent. It has been read again: check it before trying once more.".to_string(),
        _ => return None,
    })
}

/// The sentence for a failed league call from its code, `error.reason` and
/// the server's own message. The reason decides for a season conflict; an
/// unknown reason shows the server's message; a server that sends no reason
/// gets the wording by action.
pub fn conflict_text(code: Option<&str>, reason: Option<&str>, message: Option<&str>, action: Option<SeasonAction>) -> Option<String> {
    if code == Some("SEASON_CONFLICT") {
        if let Some(reason) = reason {
            return reason_text(reason)
                .or_else(|| message.map(str::trim).filter(|text| !text.is_empty()).map(str::to_string))
                .or_else(|| refusal_text(code, action));
        }
    }
    refusal_text(code, action)
}

/// What to tell the player when a league call fails.
pub fn failure_text(error: &PokerError, action: Option<SeasonAction>) -> String {
    let message = match error {
        PokerError::GameError(message) | PokerError::AuthenticationError(message) => Some(message.as_str()),
        _ => None,
    };
    conflict_text(api::error_code(error).as_deref(), api::error_reason(error).as_deref(), message, action)
        .unwrap_or_else(|| crate::services::club_service::failure_text(error))
}

/// A failed league call, read once, right where it failed.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub code: Option<String>,
    /// `error.field` of an `INVALID_LEAGUE_INPUT`.
    pub field: Option<String>,
    /// `error.reason` of a `SEASON_CONFLICT`.
    pub reason: Option<String>,
    pub text: String,
    /// No answer arrived: the write may or may not have happened.
    pub no_answer: bool,
}

impl Failure {
    pub fn is(&self, code: &str) -> bool {
        self.code.as_deref() == Some(code)
    }

    /// The state this page shows is out of date: read it again.
    pub fn is_stale(&self) -> bool {
        matches!(self.code.as_deref(), Some("SEASON_CONFLICT" | "TEMPLATE_CONFLICT" | "SEASON_NOT_FOUND" | "CLUB_FORBIDDEN" | "CLUB_NOT_FOUND"))
    }
}

pub fn failure(error: &PokerError, action: Option<SeasonAction>) -> Failure {
    Failure {
        code: api::error_code(error),
        field: api::error_field(error),
        reason: api::error_reason(error),
        text: failure_text(error, action),
        no_answer: no_answer(error),
    }
}

/// Why the server may have answered `SEASON_CONFLICT` to a new season, from
/// the club's seasons and templates as they are now (read after the refusal).
/// The first cause that fits; the dates are compared as calendar days, so an
/// overlap across different time zones is reported as possible, not certain.
///
/// `reason` is the server's `error.reason`: when present only that cause is
/// looked for (to name the season in the way), and `fallback` (the sentence
/// for the reason, or the server's message) is used when the state read does
/// not show it. Without a reason (an older server) the causes are tried in
/// turn. Only active and paused seasons hold their dates; a final or
/// archived season keeps its name.
pub fn create_conflict_reason(draft: &SeasonDraft, existing: &[Season], templates: &[Template], reason: Option<&str>, fallback: &str) -> String {
    let look = |cause: &str| reason.is_none() || reason == Some(cause);
    if look("TEMPLATE_MISSING") && !templates.iter().any(|template| template.id == draft.template_id.trim()) {
        return "The chosen template is not one of this club's templates any more. Choose another.".to_string();
    }
    let same_league: Vec<&Season> = existing.iter().filter(|season| same_label(&season.league, &draft.league)).collect();
    if let Some(twin) = same_league.iter().find(|season| same_label(&season.name, &draft.name)).filter(|_| look("NAME_TAKEN")) {
        return format!("This league already has a season called \"{}\" ({}). Names stay taken after a season is final or archived: choose another name.", twin.name, twin.status_label().to_lowercase());
    }
    let wanted = (LocalTime::parse(&draft.first_local), LocalTime::parse_date(&draft.ends_on));
    if let (true, (Some(first), Some(end))) = (look("OVERLAP"), wanted) {
        let clash = same_league.iter().filter(|season| season.is_open()).find(|season| {
            match (LocalTime::parse(&season.schedule.first_local), LocalTime::parse_date(&season.schedule.ends_on)) {
                (Some(theirs), Some(their_end)) => theirs.days() <= end.days() && their_end.days() >= first.days(),
                _ => false,
            }
        });
        if let Some(season) = clash {
            return format!(
                "The dates overlap \"{}\" of the same league, which is {} and runs from {} until {} ({}). Start after it ends, or finalize it first: a final or archived season frees its dates.",
                season.name,
                season.status_label().to_lowercase(),
                LocalTime::parse(&season.schedule.first_local).map_or_else(|| season.schedule.first_local.clone(), |first| first.date_words()),
                LocalTime::parse_date(&season.schedule.ends_on).map_or_else(|| season.schedule.ends_on.clone(), |end| end.date_words()),
                season.schedule.time_zone,
            );
        }
    }
    if look("SEASON_LIMIT") && existing.iter().filter(|season| season.is_open()).count() >= MAX_OPEN_SEASONS {
        return format!("The club already has {} active or paused seasons, which is the limit. Finalize one first.", MAX_OPEN_SEASONS);
    }
    if reason.is_some() && !fallback.trim().is_empty() {
        return fallback.to_string();
    }
    "The server could not create the season: its name or dates clash with another season of this league, or the club is at its limit. The lists have been read again; check and try once more.".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> LocalTime {
        LocalTime::parse(text).unwrap()
    }

    #[test]
    fn wall_clocks_are_parsed_strictly() {
        assert_eq!(at("2027-03-05T19:30"), LocalTime { year: 2027, month: 3, day: 5, hour: 19, minute: 30 });
        assert_eq!(at("2027-03-05T19:30:00").input_value(), "2027-03-05T19:30");
        for bad in ["", "2027-03-05", "2027-02-30T10:00", "2027-13-01T10:00", "2027-03-05T24:00", "2027-03-05T19:60", "2027-3-5T19:30", "2027-03-05 19:30", "2027-03-05T19:30Z", "2027-03-05T19:30+01:00"] {
            assert_eq!(LocalTime::parse(bad), None, "{}", bad);
        }
        assert!(LocalTime::parse("2028-02-29T00:00").is_some());
        assert!(LocalTime::parse("2027-02-29T00:00").is_none());
        assert_eq!(LocalTime::parse_date("2027-04-30").unwrap().date_value(), "2027-04-30");
        assert_eq!(LocalTime::parse_date("2027-04-31"), None);
    }

    #[test]
    fn calendar_arithmetic() {
        assert_eq!(at("1970-01-01T00:00").days(), 0);
        assert_eq!(at("1970-01-01T00:00").weekday_name(), "Thursday");
        assert_eq!(at("2027-03-05T19:30").weekday_name(), "Friday");
        assert_eq!(at("2026-12-29T09:37").weekday_name(), "Tuesday");
        assert_eq!(at("2028-03-01T00:00").days() - at("2028-02-28T00:00").days(), 2);
        assert_eq!(at("2027-03-05T19:30").minutes() - at("2027-03-04T19:00").minutes(), 1470);
        assert_eq!(at("2027-03-05T19:30").words(), "Fri 5 Mar 2027, 19:30");
        assert_eq!(at("2027-01-01T07:05").time_words(), "07:05");
    }

    #[test]
    fn ordinals_and_grouping() {
        assert_eq!([1, 2, 3, 4, 11, 12, 13, 21, 22, 31].map(ordinal), ["1st", "2nd", "3rd", "4th", "11th", "12th", "13th", "21st", "22nd", "31st"]);
        assert_eq!((group(0), group(999), group(1000), group(10_000), group(1_234_567)), ("0".into(), "999".into(), "1,000".into(), "10,000".into(), "1,234,567".into()));
    }

    fn schedule(frequency: &str, first: &str, end: &str) -> Schedule {
        Schedule { frequency: frequency.into(), time_zone: "America/Chicago".into(), first_local: first.into(), ends_on: end.into() }
    }

    #[test]
    fn schedule_in_words_uses_the_seasons_own_clock() {
        assert_eq!(
            schedule("weekly", "2027-03-05T19:30", "2027-04-30").words(),
            "Every week on Friday at 19:30, America/Chicago time, from Fri 5 Mar 2027 until Fri 30 Apr 2027"
        );
        assert_eq!(
            schedule("biweekly", "2027-03-06T09:00", "2027-06-01").words(),
            "Every two weeks on Saturday at 09:00, America/Chicago time, from Sat 6 Mar 2027 until Tue 1 Jun 2027"
        );
        assert_eq!(
            schedule("monthly", "2027-01-31T20:00", "2027-12-31").words(),
            "Every month on the 31st (the last day of a shorter month) at 20:00, America/Chicago time, from Sun 31 Jan 2027 until Fri 31 Dec 2027"
        );
        assert!(schedule("monthly", "2027-01-15T20:00", "2027-12-31").words().starts_with("Every month on the 15th at 20:00"));
        // Unreadable data is shown as it came, not guessed at.
        assert_eq!(schedule("weekly", "soon", "later").words(), "Every week, America/Chicago time");
    }

    #[test]
    fn scoring_in_words() {
        let lines = Scoring { participation: 1, by_place: vec![10, 6, 3], per_opponent_beaten: 2 }.words();
        assert_eq!(lines[0], "1 point for playing a game.");
        assert_eq!(lines[1], "Place bonus: 10 points for 1st, 6 points for 2nd, 3 points for 3rd. Players who tie for a place get the same bonus.");
        assert_eq!(lines[2], "2 points for every opponent who finishes lower.");
        assert!(lines[3].contains("not chips"));
        let plain = Scoring { participation: 0, by_place: vec![0], per_opponent_beaten: 0 }.words();
        assert_eq!((plain[0].as_str(), plain[1].as_str(), plain.len()), ("No points just for playing.", "No extra points for the finishing place.", 3));
        assert_eq!(Scoring::default(), Scoring { participation: 1, by_place: vec![10, 6, 3], per_opponent_beaten: 0 });
    }

    fn draft() -> SeasonDraft {
        SeasonDraft {
            league: "Friday Poker".into(),
            name: "Spring 2027".into(),
            template_id: "t1".into(),
            first_local: "2027-03-05T19:30".into(),
            ends_on: "2027-04-30".into(),
            frequency: "weekly".into(),
            ..SeasonDraft::new("America/Chicago".into())
        }
    }

    fn fields(errors: &FieldErrors) -> Vec<&'static str> {
        errors.iter().map(|(field, _)| *field).collect()
    }

    #[test]
    fn a_good_season_form_passes_and_keeps_the_wall_clock() {
        // "Now" is the wall clock in the season's zone (Chicago), not the viewer's.
        let now = Some(at("2027-03-05T19:29"));
        assert!(draft().problems(now, true).is_empty());
        let body = draft().body().unwrap();
        assert_eq!(body["schedule"], serde_json::json!({"firstLocal": "2027-03-05T19:30", "endsOn": "2027-04-30", "frequency": "weekly", "timeZone": "America/Chicago"}));
        assert_eq!(body["scoring"], serde_json::json!({"participation": 1, "byPlace": [10, 6, 3], "perOpponentBeaten": 0}));
        assert_eq!((body["league"].as_str(), body["templateId"].as_str()), (Some("Friday Poker"), Some("t1")));
    }

    #[test]
    fn the_first_game_must_be_in_the_future_in_the_seasons_zone() {
        // 19:30 in Chicago has passed there even if it is still earlier for a viewer further west.
        let late = draft().problems(Some(at("2027-03-05T19:30")), true);
        assert_eq!(fields(&late), ["schedule.firstLocal"]);
        assert!(late[0].1.contains("Fri 5 Mar 2027, 19:30"));
        assert!(draft().problems(Some(at("2026-03-05T19:30")), true).is_empty(), "365 days ahead");
        assert!(draft().problems(Some(at("2026-03-04T19:30")), true).is_empty(), "366 days ahead");
        assert_eq!(fields(&draft().problems(Some(at("2026-03-04T19:29")), true)), ["schedule.firstLocal"]);
    }

    #[test]
    fn the_season_window_is_366_days() {
        let now = Some(at("2027-01-01T00:00"));
        let with_end = |end: &str| SeasonDraft { ends_on: end.into(), ..draft() }.problems(now, true);
        assert_eq!(fields(&with_end("2027-03-04")), ["schedule.endsOn"]);
        assert!(with_end("2027-03-05").is_empty(), "a single game on the first day");
        // 2028 is a leap year: 5 Mar 2027 19:30 + 366 days = 5 Mar 2028 19:30; the end day counts from its midnight.
        assert!(with_end("2028-03-05").is_empty());
        assert_eq!(fields(&with_end("2028-03-06")), ["schedule.endsOn"]);
        assert_eq!(fields(&with_end("2027-02-31")), ["schedule.endsOn"]);
    }

    #[test]
    fn season_form_problems_are_named_as_the_server_names_them() {
        let empty = SeasonDraft::new(String::new()).problems(None, false);
        assert_eq!(fields(&empty), ["league", "name", "templateId", "schedule.timeZone", "schedule.firstLocal", "schedule.endsOn"]);
        let unknown_zone = SeasonDraft { time_zone: "Mars/Olympus".into(), ..draft() }.problems(None, false);
        assert_eq!(fields(&unknown_zone), ["schedule.timeZone"]);
        let scoring = SeasonDraft { participation: "10001".into(), by_place: "10, x".into(), per_opponent: "-1".into(), ..draft() };
        assert_eq!(fields(&scoring.problems(None, true)), ["scoring.participation", "scoring.perOpponentBeaten", "scoring.byPlace"]);
        let high = SeasonDraft { by_place: "10000, 10001".into(), ..draft() };
        assert_eq!(fields(&high.problems(None, true)), ["scoring.byPlace"]);
        let zero = SeasonDraft { participation: "0".into(), by_place: "0".into(), per_opponent: "10000".into(), ..draft() };
        assert!(zero.problems(None, true).is_empty());
        let long = SeasonDraft { league: "x".repeat(51), frequency: "daily".into(), ..draft() };
        assert_eq!(fields(&long.problems(None, true)), ["league", "schedule.frequency"]);
        assert_eq!(parse_list(&"1,".repeat(37)).map(|list| list.len()), Some(37));
        assert_eq!(fields(&SeasonDraft { by_place: "1,".repeat(37), ..draft() }.problems(None, true)), ["scoring.byPlace"]);
    }

    #[test]
    fn template_form() {
        let good = TemplateDraft { name: "Friday Hold'em".into(), max_players: "18".into(), min_players: "3".into(), prizes: "60, 30, 10".into(), ..TemplateDraft::default() };
        assert!(good.problems().is_empty());
        let body = good.body().unwrap();
        assert_eq!(body, serde_json::json!({"name": "Friday Hold'em", "gameType": "texas_holdem", "bettingStructure": "no_limit", "buyIn": 100,
            "maxPlayers": 18, "seatsPerTable": 9, "minPlayers": 3, "prizePercentages": [60, 30, 10], "bigBlind": 2, "handsPerLevel": 5, "timeBank": 30}));
        assert!(body.get("clubId").is_none() && body.get("startsAt").is_none());
        let bad = TemplateDraft { name: " ".into(), buy_in: "5".into(), max_players: "37".into(), seats_per_table: "2".into(), min_players: "1".into(),
            prizes: "50, 60".into(), big_blind: "1".into(), hands_per_level: "0".into(), time_bank: "121".into(), ..TemplateDraft::default() };
        assert_eq!(fields(&bad.problems()), ["name", "buyIn", "seatsPerTable", "maxPlayers", "minPlayers", "bigBlind", "handsPerLevel", "timeBank", "prizePercentages"]);
        assert!(bad.body().is_none());
        let wide = TemplateDraft { name: "x".into(), max_players: "13".into(), seats_per_table: "3".into(), ..TemplateDraft::default() };
        assert_eq!(fields(&wide.problems()), ["maxPlayers"]);
        let prizes = |text: &str, min: &str| fields(&TemplateDraft { name: "x".into(), prizes: text.into(), min_players: min.into(), ..TemplateDraft::default() }.problems());
        assert_eq!(prizes("50, 50", "2"), Vec::<&str>::new());
        assert_eq!(prizes("60, 30, 10", "2"), ["prizePercentages"]);
        assert_eq!(prizes("60, 30", "2"), ["prizePercentages"]);
        let blind = TemplateDraft { name: "x".into(), buy_in: "10".into(), big_blind: "20".into(), ..TemplateDraft::default() };
        assert_eq!(fields(&blind.problems()), ["bigBlind"]);
    }

    #[test]
    fn reads_a_season_as_the_server_sends_it() {
        let season: Season = serde_json::from_value(serde_json::json!({
            "canManage": true, "id": "s1", "club": "c1", "league": "pt League", "name": "pt Season one",
            "starts": 1798558620000u64, "ends": 1799906399999u64, "created": 1798558402830u64, "status": "active", "finalized": null,
            "templateId": "t1", "scoring": {"participation": 1, "byPlace": [10, 6, 3], "perOpponentBeaten": 2},
            "schedule": {"frequency": "weekly", "timeZone": "America/Chicago", "firstLocal": "2026-12-29T09:37", "endsOn": "2027-01-13"},
            "champion": null,
            "standings": [{"playerId": "a", "played": 1, "points": 15, "wins": 1, "prizes": 300, "username": "pt_la", "rank": 1}],
            "events": [
                {"eventId": "e1", "tournamentId": "e1", "startsAt": 1798558620000u64, "registrationClosesAt": 1798558620000u64, "status": "completed",
                 "registrationPaused": false, "registered": 3, "results": [
                    {"playerId": "b", "place": 2, "prize": 0, "username": "pt_lb", "participation": 1, "placePoints": 6, "performance": 0, "points": 7},
                    {"playerId": "a", "place": 1, "prize": 300, "username": "pt_la", "participation": 1, "placePoints": 10, "performance": 4, "points": 15}]},
                {"eventId": "e2", "tournamentId": null, "startsAt": 1799163420000u64, "registrationClosesAt": 1799163420000u64, "status": "scheduled",
                 "registrationPaused": false, "registered": 0, "results": []}]}))
        .unwrap();
        assert!(season.can_manage && season.is_active() && season.is_open() && season.champion.is_none());
        assert_eq!((season.starts, season.finalized), (Some(1798558620000.0), None));
        assert_eq!(season.schedule.time_zone, "America/Chicago");
        assert_eq!(season.scoring.per_opponent_beaten, 2);
        assert_eq!((season.events[0].tournament(), season.events[1].tournament()), (Some("e1"), None));
        assert_eq!(season.events[0].results[1].points, 15);
        assert_eq!((season.events[0].state().1.as_str(), season.events[1].state().1.as_str()), ("Finished", "Scheduled"));
        assert_eq!((season.standings[0].rank, season.standings[0].points, season.standings[0].prizes, season.standings[0].name()), (1, 15, 300, "pt_la".to_string()));
        assert_eq!((season.unsettled_games(), season.unopened_games()), (0, 1));
        assert_eq!(season.actions(), [SeasonAction::Sync, SeasonAction::Pause, SeasonAction::Finalize]);
    }

    #[test]
    fn reads_lists_and_the_champion() {
        let page = seasons_from(&serde_json::json!({"seasons": [
            {"id": "s1", "league": "L", "name": "one", "status": "archived", "finalized": 1798558630191u64,
             "champion": {"playerId": "a", "played": 1, "points": 15, "wins": 1, "prizes": 300, "username": "pt_la", "rank": 1}},
            {"league": "no id"}, {"id": "s2", "status": "paused"}], "canManage": false, "hasMore": true}));
        assert_eq!((page.seasons.len(), page.has_more, page.can_manage), (2, true, false));
        assert!(page.seasons[0].is_archived() && !page.seasons[0].is_open() && page.seasons[0].actions().is_empty());
        assert_eq!(page.seasons[0].champion.as_ref().map(|champion| champion.points), Some(15));
        assert_eq!(page.seasons[1].actions(), [SeasonAction::Resume, SeasonAction::Finalize]);
        assert_eq!(seasons_from(&serde_json::json!({})), SeasonPage::default());
        let list = templates_from(&serde_json::json!({"templates": [{"id": "t1", "created": 1798558400779u64, "name": "pt tpl", "gameType": "omaha",
            "bettingStructure": "pot_limit", "buyIn": 100, "maxPlayers": 3, "seatsPerTable": 3, "minPlayers": 2, "prizePercentages": [60, 40],
            "bigBlind": 2, "handsPerLevel": 2, "timeBank": 5}, {"name": "no id"}], "canManage": true}));
        assert_eq!((list.templates.len(), list.can_manage), (1, true));
        assert_eq!((list.templates[0].game_words(), list.templates[0].prize_words()), ("Pot-limit Omaha".to_string(), "60 / 40%".to_string()));
    }

    #[test]
    fn calendar_states_cover_what_the_server_sends() {
        let event = |status: &str, paused: bool| CalendarEvent { event_id: "e".into(), tournament_id: None, starts_at: None,
            registration_closes_at: None, status: status.into(), registered: 0, registration_paused: paused, results: vec![] };
        let label = |status: &str| event(status, false).state().1;
        assert_eq!(
            ["scheduled", "paused", "retrying", "missed", "cancelled", "registering", "running", "settling", "completed", "something_new"].map(label),
            ["Scheduled", "On hold", "Retrying", "Missed", "Cancelled", "Open for registration", "In play", "In play", "Finished", "something_new"]
        );
        assert_eq!(event("registering", true).state().1, "Registration paused");
    }

    #[test]
    fn refusals_are_read_by_code() {
        assert!(refusal_text(Some("SEASON_CONFLICT"), Some(SeasonAction::Finalize)).unwrap().contains("finished or cancelled"));
        assert!(refusal_text(Some("SEASON_CONFLICT"), Some(SeasonAction::Pause)).unwrap().contains("read again"));
        assert!(refusal_text(Some("TEMPLATE_CONFLICT"), None).unwrap().contains("new name"));
        assert!(refusal_text(Some("CLUB_FORBIDDEN"), None).unwrap().contains("owner and managers"));
        assert_eq!(refusal_text(Some("CLUB_RATE_LIMIT"), None), None);
        assert_eq!(refusal_text(None, None), None);
        // L2: `error.reason` decides for a season conflict, whatever the action.
        let by = |reason: Option<&str>, message: Option<&str>, action| conflict_text(Some("SEASON_CONFLICT"), reason, message, action).unwrap();
        for (reason, part) in [
            ("TEMPLATE_MISSING", "not one of this club's templates"),
            ("NAME_TAKEN", "choose another name"),
            ("OVERLAP", "frees its dates"),
            ("SEASON_LIMIT", "12 active or paused"),
            ("INVALID_TRANSITION", "actions shown now"),
            ("OPEN_GAMES", "finished or cancelled"),
            ("STATE_CHANGED", "check it before trying"),
        ] {
            assert!(by(Some(reason), Some("server words"), Some(SeasonAction::Archive)).contains(part), "{}", reason);
        }
        // An unknown reason shows the server's message; no reason (an older
        // server) falls back to the wording by action.
        assert_eq!(by(Some("SOMETHING_NEW"), Some("Season is locked"), None), "Season is locked");
        assert!(by(Some("SOMETHING_NEW"), Some(" "), Some(SeasonAction::Finalize)).contains("finished or cancelled"));
        assert!(by(None, Some("Season conflict"), Some(SeasonAction::Archive)).contains("Only a final season"));
        // The reason belongs to SEASON_CONFLICT only.
        assert!(conflict_text(Some("TEMPLATE_CONFLICT"), Some("OVERLAP"), None, None).unwrap().contains("new name"));
        assert_eq!(conflict_text(Some("CLUB_RATE_LIMIT"), Some("OVERLAP"), None, None), None);
        assert!(server_field_text("schedule.endsOn").contains("last day") && server_field_text("schedule.firstLocal").contains("366 days"));
        assert_eq!((form_field("schedule.firstLocal"), form_field("schedule"), form_field("scoring.byPlace.1"), form_field("offset")), ("schedule.firstLocal", "schedule", "scoring.byPlace", "form"));
    }

    #[test]
    fn a_refused_season_is_explained_from_fresh_state() {
        let existing: Season = serde_json::from_value(serde_json::json!({"id": "s1", "league": "Friday Poker", "name": "Winter", "status": "finalized",
            "schedule": {"frequency": "weekly", "timeZone": "America/Chicago", "firstLocal": "2027-01-08T19:30", "endsOn": "2027-03-05"}})).unwrap();
        let template: Template = serde_json::from_value(serde_json::json!({"id": "t1", "name": "x"})).unwrap();
        let reason = |draft: &SeasonDraft, seasons: &[Season], templates: &[Template]| create_conflict_reason(draft, seasons, templates, None, "");
        assert!(reason(&draft(), &[], &[]).contains("template"));
        // A final season has released its dates (L1); an active or paused one
        // that ends on the day the new one starts is an overlap.
        assert!(reason(&draft(), &[existing.clone()], &[template.clone()]).starts_with("The server could not create"));
        let paused = Season { status: "paused".into(), ..existing.clone() };
        let text = reason(&draft(), &[paused.clone()], &[template.clone()]);
        assert!(text.contains("overlap \"Winter\"") && text.contains("which is paused") && text.contains("frees its dates"), "{}", text);
        // With the server's reason only that cause is looked for.
        let by = |cause: &str, draft: &SeasonDraft, seasons: &[Season]| create_conflict_reason(draft, seasons, &[], Some(cause), "fallback text");
        assert!(by("OVERLAP", &draft(), &[paused.clone()]).contains("overlap \"Winter\""));
        assert_eq!(by("OVERLAP", &draft(), &[existing.clone()]), "fallback text");
        assert_eq!(by("NAME_TAKEN", &draft(), &[paused.clone()]), "fallback text");
        assert!(by("NAME_TAKEN", &SeasonDraft { name: "Winter".into(), ..draft() }, &[existing.clone()]).contains("called \"Winter\" (final)"));
        assert!(by("TEMPLATE_MISSING", &draft(), &[]).contains("template"));
        assert_eq!(by("SEASON_LIMIT", &draft(), &[]), "fallback text");
        let same_name = SeasonDraft { name: "Winter".into(), ..draft() };
        assert!(reason(&same_name, &[existing.clone()], &[template.clone()]).contains("already has a season called"));
        let other_league = SeasonDraft { league: "Sunday".into(), ..draft() };
        assert!(reason(&other_league, &[existing.clone()], &[template.clone()]).starts_with("The server could not create"));
        let open: Vec<Season> = (0..12).map(|index| Season { id: index.to_string(), league: format!("L{}", index), status: "paused".into(), ..existing.clone() }).collect();
        assert!(reason(&draft(), &open, &[template]).contains("12 active or paused"));
    }
}
