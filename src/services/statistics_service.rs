// Advanced player statistics: `GET /api/players/me/statistics/advanced`.
// The report is private to the signed-in player. Nothing of it is kept by
// this module or written to browser storage: the page holds the latest
// answer in memory and drops it on sign-out.
//
// Shapes read from the backend source and recorded from staging (release
// bcee4e78d68c):
//
// * Query: `format` (`cash` | `tournament`), `gameType` (`all` |
//   `texas_holdem` | `omaha`), `scope` (`standard` | `club` | `all`),
//   `interval` (`day` | `week` | `month`), and either `days` (1-90, ending
//   on `endDate` or today) or `startDate` with an optional `endDate`
//   (`YYYY-MM-DD`, UTC, inclusive). A key may appear once; unknown keys,
//   `days` together with `startDate`, an end after today, a start more than
//   89 UTC days before today or after the end are all refused with 400
//   `INVALID_STATISTICS_QUERY` with `error.field`: the query key the
//   refusal is about (`period`, `startDate`, …, or a key this client never
//   sends, which is then untrusted text).
// * 200 `data`: `{version, format, gameType, scope, interval, startDate,
//   endDate, summary, positions: [{position, ...metrics}], streets:
//   [{street, bets, raises, calls, checks, folds, aggressionFactor,
//   aggressionFrequency}] (always flop, turn, river), trends: [{startDate,
//   endDate, ...metrics, cumulativeNetChips, cumulativeNetBigBlinds}]}`.
//   Metrics: `handsPlayed, handsWon, handsWonPercent, netChips,
//   netBigBlinds, bigBlindsPer100, trackedHands, vpipHands, vpip, pfrHands,
//   pfr, bets, raises, calls, checks, folds, aggressionFactor,
//   aggressionFrequency, flopsSeen, showdowns, showdownWins,
//   wentToShowdown, wonAtShowdown`. A rate is `null` when its denominator
//   is zero. `positions` arrives in table order starting at the button
//   (`Unknown`, for older hands without seat data, last): rows are shown in
//   response order and never re-sorted here.
// * 202 `data: {status: "preparing"}` with `Retry-After: 2`: repeat the
//   identical request. 429 with `Retry-After` (30 statistics requests a
//   minute per account). 503 `STATISTICS_UNAVAILABLE`.
// * `Cache-Control: private, no-store`; `Retry-After` is exposed to pages.
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// The oldest selectable date is today minus this many UTC days.
pub const RETENTION_DAYS: i64 = 89;
pub const DEFAULT_DAYS: u32 = 30;
pub const PRESET_DAYS: [u32; 3] = [7, 30, 90];
/// The page reads again for a settled hand or a shown tab at most this often.
pub const REFRESH_MIN_MS: f64 = 10_000.0;
/// Seconds to wait before repeating a `preparing` request when the server
/// names none.
pub const PREPARING_RETRY_S: u32 = 2;
/// A report still `preparing` after this many repeats is left to the player.
pub const PREPARING_MAX_REPEATS: u32 = 15;
/// Waits before the automatic retries of a 503, in milliseconds.
pub const UNAVAILABLE_BACKOFF_MS: [u32; 3] = [2_000, 8_000, 20_000];
const DAY_MS: f64 = 86_400_000.0;

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $wire:literal, $label:literal;)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub enum $name { $($(#[$vmeta])* $variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The value the API and the page address use.
            pub fn wire(self) -> &'static str {
                match self { $($name::$variant => $wire),+ }
            }

            /// The choice in plain words.
            pub fn label(self) -> &'static str {
                match self { $($name::$variant => $label),+ }
            }

            pub fn from_wire(text: &str) -> Option<Self> {
                match text { $($wire => Some($name::$variant),)+ _ => None }
            }
        }
    };
}

choice! {
    /// Cash games or tournaments. A report never mixes them.
    Format {
        #[default] Cash => "cash", "Cash games";
        Tournament => "tournament", "Tournaments";
    }
}

choice! {
    Game {
        #[default] All => "all", "Hold'em and Omaha";
        Holdem => "texas_holdem", "Texas Hold'em";
        Omaha => "omaha", "Omaha";
    }
}

choice! {
    /// Which games count: `standard` is everything outside clubs (a table
    /// with a password that is not a club's still counts as standard).
    Scope {
        #[default] Standard => "standard", "Games outside clubs";
        Club => "club", "Club games only";
        All => "all", "All games, with clubs";
    }
}

choice! {
    /// How the trend is grouped. It changes nothing else in the report.
    Interval {
        #[default] Day => "day", "By day";
        Week => "week", "By week";
        Month => "month", "By month";
    }
}

/// The dates a report covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Period {
    /// The most recent N UTC dates, today included.
    Days(u32),
    /// Inclusive UTC dates, `YYYY-MM-DD`.
    Custom { start: String, end: String },
}

impl Default for Period {
    fn default() -> Self {
        Period::Days(DEFAULT_DAYS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filters {
    pub format: Format,
    pub game: Game,
    pub scope: Scope,
    pub interval: Interval,
    pub period: Period,
}

/// A filter of the page address that could not be used. `filter` is the
/// name shown to the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The filter's name; owned when it is a key the server named that this
    /// client does not know.
    pub filter: std::borrow::Cow<'static, str>,
    pub text: String,
}

fn problem(filter: impl Into<std::borrow::Cow<'static, str>>, text: impl Into<String>) -> Problem {
    Problem { filter: filter.into(), text: text.into() }
}

/// Days since 1 January 1970 of a `YYYY-MM-DD` date; `None` unless it is
/// exactly that form and a real calendar date.
pub fn day_number(date: &str) -> Option<i64> {
    let bytes = date.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?;
    Some((parsed - epoch).num_days())
}

/// The `YYYY-MM-DD` date of a day number.
pub fn date_of(day: i64) -> String {
    chrono::NaiveDate::from_ymd_opt(1970, 1, 1)
        .and_then(|epoch| epoch.checked_add_signed(chrono::Duration::days(day)))
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Today's UTC day number from a clock in Unix milliseconds.
pub fn today_from(now_ms: f64) -> i64 {
    (now_ms / DAY_MS).floor() as i64
}

/// "5 Dec 2026" for `2026-12-05`; the text itself when it is no date.
pub fn date_words(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|parsed| parsed.format("%-d %b %Y").to_string())
        .unwrap_or_else(|_| date.to_string())
}

/// "5 Dec" for an axis label.
pub fn date_short(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|parsed| parsed.format("%-d %b").to_string())
        .unwrap_or_else(|_| date.to_string())
}

/// Check custom dates against the server's rules, with `today` as a UTC
/// day number: both real dates, start not after end, end not after today,
/// start within the last 90 UTC days.
pub fn check_dates(start: &str, end: &str, today: i64) -> Result<(), Problem> {
    let oldest = today - RETENTION_DAYS;
    let Some(first) = day_number(start) else {
        return Err(problem("Start date", "Enter the start date as a calendar date."));
    };
    let Some(last) = day_number(end) else {
        return Err(problem("End date", "Enter the end date as a calendar date."));
    };
    if last > today {
        return Err(problem(
            "End date",
            format!("The end date cannot be after today ({} UTC).", date_words(&date_of(today))),
        ));
    }
    if first > last {
        return Err(problem("Start date", "The start date cannot be after the end date."));
    }
    if first < oldest {
        return Err(problem(
            "Start date",
            format!(
                "Statistics go back 90 days. The earliest start date is {} (UTC).",
                date_words(&date_of(oldest))
            ),
        ));
    }
    Ok(())
}

fn pairs(query: &str) -> Vec<(String, String)> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key.to_string(), value.replace('+', " ").replace("%2B", "+").replace("%2b", "+"))
        })
        .collect()
}

impl Filters {
    /// Read the filters from the page address. Every part that cannot be
    /// used falls back to the server's default and is reported, so a stale
    /// or hand-edited link still shows a report and says what was changed.
    pub fn from_query(query: &str, today: i64) -> (Filters, Vec<Problem>) {
        let mut filters = Filters::default();
        let mut problems = Vec::new();
        let (mut days, mut start, mut end) = (None::<String>, None::<String>, None::<String>);
        let mut seen: Vec<String> = Vec::new();
        for (key, value) in pairs(query) {
            let known = matches!(
                key.as_str(),
                "format" | "gameType" | "scope" | "interval" | "days" | "startDate" | "endDate"
            );
            if known && seen.contains(&key) {
                problems.push(problem(filter_name(&key), "It was given twice; the first value is used."));
                continue;
            }
            seen.push(key.clone());
            match key.as_str() {
                "format" => match Format::from_wire(&value) {
                    Some(format) => filters.format = format,
                    None => problems.push(problem("Format", "Unknown format; cash games are shown.")),
                },
                "gameType" => match Game::from_wire(&value) {
                    Some(game) => filters.game = game,
                    None => problems.push(problem("Game", "Unknown game; both games are shown.")),
                },
                "scope" => match Scope::from_wire(&value) {
                    Some(scope) => filters.scope = scope,
                    None => problems.push(problem("Games included", "Unknown choice; games outside clubs are shown.")),
                },
                "interval" => match Interval::from_wire(&value) {
                    Some(interval) => filters.interval = interval,
                    None => problems.push(problem("Trend grouping", "Unknown grouping; the trend is shown by day.")),
                },
                "days" => days = Some(value),
                "startDate" => start = Some(value),
                "endDate" => end = Some(value),
                // `unit` belongs to the page; anything else is ignored and
                // never sent on.
                _ => {}
            }
        }
        let fallback = || format!("The last {} days are shown.", DEFAULT_DAYS);
        match (days, start, end) {
            (None, None, None) => {}
            (Some(days), None, None) => match days.parse::<u32>() {
                Ok(count) if (1..=90).contains(&count) && !days.starts_with('0') && !days.starts_with('+') => {
                    filters.period = Period::Days(count)
                }
                _ => problems.push(problem("Period", format!("The number of days must be 1 to 90. {}", fallback()))),
            },
            (Some(_), _, _) => {
                problems.push(problem("Period", format!("A number of days and dates cannot be combined. {}", fallback())))
            }
            (None, start, end) => {
                let end = end.unwrap_or_else(|| date_of(today));
                match start {
                    None => problems.push(problem("Start date", format!("An end date needs a start date. {}", fallback()))),
                    Some(start) => match check_dates(&start, &end, today) {
                        Ok(()) => filters.period = Period::Custom { start, end },
                        Err(found) => problems.push(problem(found.filter, format!("{} {}", found.text, fallback()))),
                    },
                }
            }
        }
        (filters, problems)
    }

    /// The members in the API's names, defaults left out, in a fixed order.
    /// Used both for the request and for the page address, so a link
    /// reproduces the request.
    pub fn pairs(&self) -> Vec<(&'static str, String)> {
        let mut list = Vec::new();
        if self.format != Format::default() {
            list.push(("format", self.format.wire().to_string()));
        }
        if self.game != Game::default() {
            list.push(("gameType", self.game.wire().to_string()));
        }
        if self.scope != Scope::default() {
            list.push(("scope", self.scope.wire().to_string()));
        }
        match &self.period {
            Period::Days(days) if *days != DEFAULT_DAYS => list.push(("days", days.to_string())),
            Period::Days(_) => {}
            Period::Custom { start, end } => {
                list.push(("startDate", start.clone()));
                list.push(("endDate", end.clone()));
            }
        }
        if self.interval != Interval::default() {
            list.push(("interval", self.interval.wire().to_string()));
        }
        list
    }

    /// The request path with its query.
    pub fn path(&self) -> String {
        let query: Vec<String> = self.pairs().into_iter().map(|(key, value)| format!("{}={}", key, value)).collect();
        if query.is_empty() {
            "/api/players/me/statistics/advanced".to_string()
        } else {
            format!("/api/players/me/statistics/advanced?{}", query.join("&"))
        }
    }

    /// Everything but the trend grouping, for telling "same selection,
    /// other grouping" from a new selection.
    pub fn same_selection(&self, other: &Filters) -> bool {
        self.format == other.format && self.game == other.game && self.scope == other.scope && self.period == other.period
    }
}

fn filter_name(key: &str) -> &'static str {
    match key {
        "format" => "Format",
        "gameType" => "Game",
        "scope" => "Games included",
        "interval" => "Trend grouping",
        "startDate" => "Start date",
        "endDate" => "End date",
        _ => "Period",
    }
}

// ---------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------

fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_u64().or_else(|| number.as_f64().map(|n| n.max(0.0) as u64)).unwrap_or(0),
        _ => 0,
    })
}

fn amount<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_f64().filter(|n| n.is_finite()).unwrap_or(0.0))
}

/// A rate: `None` when the server sent `null` (nothing to divide by).
fn rate<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_f64().filter(|n| n.is_finite()))
}

/// The counts and rates of a selection, a position or a period.
impl Metrics {
    /// The share of settled hands won: the server's `handsWonPercent`, or,
    /// if a report comes without it, the same figure from the two counts
    /// (two decimals, a dash with no hands).
    pub fn won_percent(&self) -> Option<f64> {
        self.hands_won_percent.or_else(|| {
            (self.hands_played > 0).then(|| (self.hands_won as f64 * 10_000.0 / self.hands_played as f64).round() / 100.0)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Metrics {
    #[serde(deserialize_with = "count")]
    pub hands_played: u64,
    #[serde(deserialize_with = "count")]
    pub hands_won: u64,
    #[serde(deserialize_with = "rate")]
    pub hands_won_percent: Option<f64>,
    #[serde(deserialize_with = "amount")]
    pub net_chips: f64,
    #[serde(deserialize_with = "amount")]
    pub net_big_blinds: f64,
    #[serde(deserialize_with = "rate")]
    pub big_blinds_per_100: Option<f64>,
    /// Hands with a complete action record: the denominator of VPIP and PFR.
    #[serde(deserialize_with = "count")]
    pub tracked_hands: u64,
    #[serde(deserialize_with = "count")]
    pub vpip_hands: u64,
    #[serde(deserialize_with = "rate")]
    pub vpip: Option<f64>,
    #[serde(deserialize_with = "count")]
    pub pfr_hands: u64,
    #[serde(deserialize_with = "rate")]
    pub pfr: Option<f64>,
    #[serde(deserialize_with = "count")]
    pub bets: u64,
    #[serde(deserialize_with = "count")]
    pub raises: u64,
    #[serde(deserialize_with = "count")]
    pub calls: u64,
    #[serde(deserialize_with = "count")]
    pub checks: u64,
    #[serde(deserialize_with = "count")]
    pub folds: u64,
    /// (bets + raises) / calls: a ratio, never a percentage.
    #[serde(deserialize_with = "rate")]
    pub aggression_factor: Option<f64>,
    #[serde(deserialize_with = "rate")]
    pub aggression_frequency: Option<f64>,
    #[serde(deserialize_with = "count")]
    pub flops_seen: u64,
    #[serde(deserialize_with = "count")]
    pub showdowns: u64,
    #[serde(deserialize_with = "count")]
    pub showdown_wins: u64,
    #[serde(deserialize_with = "rate")]
    pub went_to_showdown: Option<f64>,
    #[serde(deserialize_with = "rate")]
    pub won_at_showdown: Option<f64>,
}

impl Metrics {
    /// The postflop actions the aggression frequency divides by.
    pub fn aggression_sample(&self) -> u64 {
        self.bets + self.raises + self.calls + self.folds
    }

    /// True when some hands have no complete action record, so the betting
    /// figures cover fewer hands than the results do.
    pub fn partly_tracked(&self) -> bool {
        self.tracked_hands < self.hands_played
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct PositionRow {
    #[serde(default)]
    pub position: String,
    #[serde(flatten)]
    pub metrics: Metrics,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StreetRow {
    pub street: String,
    #[serde(deserialize_with = "count")]
    pub bets: u64,
    #[serde(deserialize_with = "count")]
    pub raises: u64,
    #[serde(deserialize_with = "count")]
    pub calls: u64,
    #[serde(deserialize_with = "count")]
    pub checks: u64,
    #[serde(deserialize_with = "count")]
    pub folds: u64,
    #[serde(deserialize_with = "rate")]
    pub aggression_factor: Option<f64>,
    #[serde(deserialize_with = "rate")]
    pub aggression_frequency: Option<f64>,
}

impl StreetRow {
    pub fn aggression_sample(&self) -> u64 {
        self.bets + self.raises + self.calls + self.folds
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendRow {
    #[serde(default)]
    pub start_date: String,
    #[serde(default)]
    pub end_date: String,
    #[serde(flatten)]
    pub metrics: Metrics,
    /// From the start of the selection up to and including this period.
    #[serde(default, deserialize_with = "amount")]
    pub cumulative_net_chips: f64,
    #[serde(default, deserialize_with = "amount")]
    pub cumulative_net_big_blinds: f64,
}

/// A complete report. The filters and dates are the ones the server used.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub game_type: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub interval: String,
    #[serde(default)]
    pub start_date: String,
    #[serde(default)]
    pub end_date: String,
    pub summary: Metrics,
    #[serde(default)]
    pub positions: Vec<PositionRow>,
    #[serde(default)]
    pub streets: Vec<StreetRow>,
    #[serde(default)]
    pub trends: Vec<TrendRow>,
}

impl Report {
    /// How many UTC dates the report covers, both ends included.
    pub fn day_count(&self) -> Option<i64> {
        Some(day_number(&self.end_date)? - day_number(&self.start_date)? + 1)
    }

    /// The server's filters in plain words, e.g. "Cash games · Hold'em and
    /// Omaha · Games outside clubs".
    pub fn selection_words(&self) -> String {
        let format = Format::from_wire(&self.format).map_or(self.format.as_str(), |known| known.label());
        let game = Game::from_wire(&self.game_type).map_or(self.game_type.as_str(), |known| known.label());
        let scope = Scope::from_wire(&self.scope).map_or(self.scope.as_str(), |known| known.label());
        format!("{} · {} · {}", format, game, scope)
    }

    pub fn is_tournament(&self) -> bool {
        self.format == Format::Tournament.wire()
    }
}

/// The filter a refusal names (`error.field`), as `(label, control)`:
/// the control is the query key when it is one this page sends, so the
/// page can mark it. Any other key came from the server as free text: it is
/// cut to a short run of plain characters, quoted, and never used as
/// anything but text.
pub fn refused_field(field: &str) -> (String, Option<&'static str>) {
    let known = ["format", "gameType", "scope", "days", "interval", "startDate", "endDate"].into_iter().find(|key| *key == field);
    match known {
        Some(key) => (filter_name(key).to_string(), Some(key)),
        // The server's name for the period as a whole.
        None if field == "period" => ("Period".to_string(), Some("days")),
        None => {
            let plain: String = field.chars().filter(|c| !c.is_control()).take(40).collect();
            (format!("The filter \u{201c}{}\u{201d}", plain.trim()), None)
        }
    }
}

/// What a position label stands for.
pub fn position_words(label: &str) -> &'static str {
    match label {
        "BTN/SB" => "Button and small blind (heads-up)",
        "BTN" => "Button",
        "SB" => "Small blind",
        "BB" => "Big blind",
        "UTG" => "Under the gun (first to act)",
        "UTG+1" => "Under the gun plus one",
        "UTG+2" => "Under the gun plus two",
        "UTG+3" => "Under the gun plus three",
        "LJ" => "Lojack",
        "HJ" => "Hijack",
        "CO" => "Cutoff",
        "Unknown" => "Seat layout was not recorded",
        _ => "",
    }
}

// ---------------------------------------------------------------------------
// Number formatting
// ---------------------------------------------------------------------------

const DASH: &str = "–";
const MINUS: &str = "−";

fn grouped(whole: u64) -> String {
    let digits = whole.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A number with thousands separators and at most two decimals, without
/// trailing zeros: `1234.5` is "1,234.5", `3.0` is "3". No sign.
fn magnitude(value: f64) -> String {
    let cents = (value.abs() * 100.0).round() as u64;
    let (whole, part) = (cents / 100, cents % 100);
    match part {
        0 => grouped(whole),
        part if part % 10 == 0 => format!("{}.{}", grouped(whole), part / 10),
        part => format!("{}.{:02}", grouped(whole), part),
    }
}

/// A count with thousands separators.
pub fn count_text(value: u64) -> String {
    grouped(value)
}

/// A percentage on the 0-100 scale: "16.67%", a real zero as "0%", and a
/// dash when there is nothing to divide by.
pub fn percent_text(value: Option<f64>) -> String {
    match value {
        None => DASH.to_string(),
        Some(value) if value < 0.0 => format!("{}{}%", MINUS, magnitude(value)),
        Some(value) => format!("{}%", magnitude(value)),
    }
}

/// A ratio such as the aggression factor: "3", "1.5", "0", or a dash.
/// Never a percent sign.
pub fn ratio_text(value: Option<f64>) -> String {
    match value {
        None => DASH.to_string(),
        Some(value) if value < 0.0 => format!("{}{}", MINUS, magnitude(value)),
        Some(value) => magnitude(value),
    }
}

/// A signed amount: "+54", "−345" (a real minus sign), "0".
pub fn signed_text(value: f64) -> String {
    let text = magnitude(value);
    if text == "0" {
        text
    } else if value < 0.0 {
        format!("{}{}", MINUS, text)
    } else {
        format!("+{}", text)
    }
}

/// A signed rate that may be missing (big blinds per 100 hands).
pub fn signed_rate_text(value: Option<f64>) -> String {
    value.map_or_else(|| DASH.to_string(), signed_text)
}

/// A short axis label: "0", "250", "1.2k", "−3.4M".
pub fn compact_text(value: f64) -> String {
    let size = value.abs();
    let (scaled, suffix) = if size >= 1e9 {
        (size / 1e9, "B")
    } else if size >= 1e6 {
        (size / 1e6, "M")
    } else if size >= 1e4 {
        (size / 1e3, "k")
    } else {
        (size, "")
    };
    let rounded = if suffix.is_empty() { (scaled * 100.0).round() / 100.0 } else { (scaled * 10.0).round() / 10.0 };
    let text = format!("{}{}", magnitude(rounded), suffix);
    if value < 0.0 && text != "0" {
        format!("{}{}", MINUS, text)
    } else {
        text
    }
}

/// "4 of 24" for a sample size; "none" when there is nothing to count.
pub fn sample_text(part: u64, whole: u64, noun: &str) -> String {
    if whole == 0 {
        format!("no {}", noun)
    } else {
        format!("{} of {} {}", grouped(part), grouped(whole), noun)
    }
}

// ---------------------------------------------------------------------------
// Chart geometry
// ---------------------------------------------------------------------------

/// Where to draw a single series. All coordinates are in the units of the
/// box given to `scale`.
#[derive(Debug, Clone, PartialEq)]
pub struct Scaled {
    /// One `(x, y)` per value, left to right.
    pub points: Vec<(f64, f64)>,
    /// The `y` of the value zero (always inside the plot).
    pub zero_y: f64,
    /// Axis ticks as `(value, y)`, bottom to top; zero is always one.
    pub ticks: Vec<(f64, f64)>,
    pub low: f64,
    pub high: f64,
}

/// The plot area inside the drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plot {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// A round step so that about `wanted` steps cover `span`.
fn nice_step(span: f64, wanted: f64) -> f64 {
    let raw = span / wanted;
    if !(raw.is_finite() && raw > 0.0) {
        return 1.0;
    }
    let power = 10f64.powf(raw.log10().floor());
    let unit = raw / power;
    let rounded = if unit <= 1.0 {
        1.0
    } else if unit <= 2.0 {
        2.0
    } else if unit <= 2.5 {
        2.5
    } else if unit <= 5.0 {
        5.0
    } else {
        10.0
    };
    rounded * power
}

/// Place `values` in `plot`. The value axis always includes zero and ends
/// on round ticks; a flat series still gets a band around it; values that
/// are not finite count as zero. One value sits in the middle; no values
/// give no points.
pub fn scale(values: &[f64], plot: Plot) -> Scaled {
    let clean: Vec<f64> = values.iter().map(|value| if value.is_finite() { *value } else { 0.0 }).collect();
    let lowest = clean.iter().copied().fold(0.0, f64::min);
    let highest = clean.iter().copied().fold(0.0, f64::max);
    let span = if highest - lowest > 0.0 { highest - lowest } else { 2.0 };
    let step = nice_step(span, 4.0);
    let mut low = (lowest / step).floor() * step;
    let mut high = (highest / step).ceil() * step;
    if high - low <= 0.0 {
        low = -step;
        high = step;
    }
    let height = plot.bottom - plot.top;
    let y_of = |value: f64| plot.bottom - (value - low) / (high - low) * height;
    let steps = ((high - low) / step).round().max(1.0) as usize;
    let ticks = (0..=steps)
        .map(|index| {
            let value = low + step * index as f64;
            // Keep zero exact: sums of steps drift.
            let value = if value.abs() < step * 1e-9 { 0.0 } else { value };
            (value, y_of(value))
        })
        .collect();
    let width = plot.right - plot.left;
    let points = match clean.len() {
        0 => Vec::new(),
        1 => vec![(plot.left + width / 2.0, y_of(clean[0]))],
        many => clean
            .iter()
            .enumerate()
            .map(|(index, value)| (plot.left + width * index as f64 / (many - 1) as f64, y_of(*value)))
            .collect(),
    };
    Scaled { points, zero_y: y_of(0.0), ticks, low, high }
}

/// Which of `count` periods get a label on the time axis when at most
/// `room` labels fit: the last period and every `stride`-th one before it,
/// so the labels are evenly spaced.
pub fn label_indexes(count: usize, room: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let room = room.max(2);
    let stride = if count <= room { 1 } else { (count - 1).div_ceil(room - 1) };
    let mut picked: Vec<usize> = (0..count).rev().step_by(stride).collect();
    picked.reverse();
    picked
}

/// A period for an axis label: "5 Dec", "28-29 Dec" (with an en dash) or
/// "28 Dec-3 Jan".
pub fn period_short(start: &str, end: &str) -> String {
    let parse = |date: &str| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok();
    match (parse(start), parse(end)) {
        (Some(first), Some(last)) if first == last => first.format("%-d %b").to_string(),
        (Some(first), Some(last)) if first.format("%Y-%m").to_string() == last.format("%Y-%m").to_string() => {
            format!("{}\u{2013}{}", first.format("%-d"), last.format("%-d %b"))
        }
        (Some(first), Some(last)) => format!("{}\u{2013}{}", first.format("%-d %b"), last.format("%-d %b")),
        _ => start.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Keeping only the latest request
// ---------------------------------------------------------------------------

/// Hands out a ticket per request; only the newest ticket's answer counts.
/// A new filter, a refresh, a sign-out and leaving the page each take a
/// new ticket, which makes every answer still on its way stale.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tickets {
    latest: u64,
}

impl Tickets {
    pub fn take(&mut self) -> u64 {
        self.latest = self.latest.wrapping_add(1);
        self.latest
    }

    pub fn is_current(&self, ticket: u64) -> bool {
        ticket == self.latest
    }
}

/// How long to wait before a refresh asked for now may run, given when the
/// last request was sent: zero when `REFRESH_MIN_MS` has passed.
pub fn refresh_wait_ms(last_request_ms: f64, now_ms: f64) -> f64 {
    (REFRESH_MIN_MS - (now_ms - last_request_ms)).clamp(0.0, REFRESH_MIN_MS)
}

// ---------------------------------------------------------------------------
// The request
// ---------------------------------------------------------------------------

/// What one request found.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Ready(Box<Report>),
    /// 202: repeat the identical request after this many seconds.
    Preparing(u32),
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// 400: the server did not accept the filters. With `error.field`, the
    /// query key it is about, exactly as the server sent it (untrusted).
    Invalid(Option<String>),
    /// 401: the API layer has already ended the session.
    SignedOut,
    /// 429: wait this many seconds.
    Limited(u32),
    /// 503.
    Unavailable,
    Other(String),
}

/// Sort a refusal by its status, then its code.
pub fn failure_from(status: Option<u16>, code: Option<&str>, field: Option<&str>, retry_after: Option<u64>, message: &str) -> Failure {
    match (status, code) {
        (Some(400), _) | (_, Some("INVALID_STATISTICS_QUERY")) => {
            Failure::Invalid(field.map(str::trim).filter(|field| !field.is_empty()).map(str::to_string))
        }
        (Some(401), _) => Failure::SignedOut,
        (Some(429), _) => Failure::Limited(retry_after.unwrap_or(60).clamp(1, 600) as u32),
        (Some(503), _) | (_, Some("STATISTICS_UNAVAILABLE")) => Failure::Unavailable,
        _ => Failure::Other(message.to_string()),
    }
}

/// Read a 200 or 202 body.
pub fn outcome_from(status: u16, retry_after: Option<u32>, data: &Value) -> Result<Outcome, Failure> {
    let preparing = status == 202 || data.get("status").and_then(Value::as_str) == Some("preparing");
    if preparing {
        return Ok(Outcome::Preparing(retry_after.unwrap_or(PREPARING_RETRY_S).clamp(1, 60)));
    }
    serde_json::from_value::<Report>(data.clone())
        .map(|report| Outcome::Ready(Box::new(report)))
        .map_err(|_| Failure::Other("The server sent a report this app could not read.".to_string()))
}

/// One request for these filters. Nothing is cached.
pub async fn fetch(filters: &Filters) -> Result<Outcome, Failure> {
    match api::get_with_status(&filters.path(), Auth::Bearer).await {
        Ok(answer) => outcome_from(answer.status, answer.retry_after, &answer.data),
        Err(error) => {
            let message = match &error {
                PokerError::GameError(message)
                | PokerError::AuthenticationError(message)
                | PokerError::NetworkError(message)
                | PokerError::WebSocketError(message)
                | PokerError::Unknown(message) => message.clone(),
                PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
            };
            let status = api::error_status(&error).or(matches!(error, PokerError::AuthenticationError(_)).then_some(401));
            Err(failure_from(
                status,
                api::error_code(&error).as_deref(),
                api::error_field(&error).as_deref(),
                api::retry_after_seconds(&error),
                &message,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 29 December 2026.
    const TODAY: i64 = 20_816;

    fn plot() -> Plot {
        Plot { left: 40.0, top: 10.0, right: 340.0, bottom: 210.0 }
    }

    #[test]
    fn day_numbers_and_dates() {
        assert_eq!(date_of(TODAY), "2026-12-29");
        assert_eq!(day_number("2026-12-29"), Some(TODAY));
        assert_eq!(day_number("1970-01-01"), Some(0));
        assert_eq!(today_from(1_798_560_000_000.0), TODAY);
        for bad in ["2026-02-30", "2026-13-01", "2026-1-05", "20261229", "2026-12-29T00:00", "", "abcd-ef-gh", " 2026-12-29"] {
            assert_eq!(day_number(bad), None, "{}", bad);
        }
        assert_eq!(date_words("2026-12-05"), "5 Dec 2026");
        assert_eq!(date_short("2026-12-05"), "5 Dec");
        assert_eq!(date_words("soon"), "soon");
    }

    #[test]
    fn default_filters_ask_for_the_bare_path() {
        let filters = Filters::default();
        assert_eq!(filters.path(), "/api/players/me/statistics/advanced");
        assert!(filters.pairs().is_empty());
        assert_eq!(Filters::from_query("", TODAY), (Filters::default(), vec![]));
        assert_eq!(Filters::from_query("?", TODAY), (Filters::default(), vec![]));
    }

    #[test]
    fn the_guide_examples_build_and_read_back() {
        let omaha = Filters { game: Game::Omaha, period: Period::Days(7), ..Filters::default() };
        assert_eq!(omaha.path(), "/api/players/me/statistics/advanced?gameType=omaha&days=7");
        let club = Filters {
            format: Format::Tournament,
            scope: Scope::Club,
            period: Period::Days(90),
            interval: Interval::Week,
            ..Filters::default()
        };
        assert_eq!(
            club.path(),
            "/api/players/me/statistics/advanced?format=tournament&scope=club&days=90&interval=week"
        );
        for filters in [omaha, club] {
            let query: Vec<String> = filters.pairs().into_iter().map(|(key, value)| format!("{}={}", key, value)).collect();
            assert_eq!(Filters::from_query(&format!("?{}", query.join("&")), TODAY), (filters, vec![]));
        }
    }

    #[test]
    fn custom_dates_are_sent_as_a_pair_and_never_with_days() {
        let filters = Filters {
            period: Period::Custom { start: "2026-12-01".into(), end: "2026-12-24".into() },
            ..Filters::default()
        };
        assert_eq!(filters.path(), "/api/players/me/statistics/advanced?startDate=2026-12-01&endDate=2026-12-24");
        assert!(!filters.path().contains("days="));
        // A link with only a start date ends today.
        let (read, problems) = Filters::from_query("?startDate=2026-12-01", TODAY);
        assert!(problems.is_empty());
        assert_eq!(read.period, Period::Custom { start: "2026-12-01".into(), end: "2026-12-29".into() });
    }

    #[test]
    fn the_page_only_setting_and_unknown_keys_are_never_sent() {
        let (filters, problems) = Filters::from_query("?unit=chips&playerId=abc&format=tournament", TODAY);
        assert!(problems.is_empty());
        assert_eq!(filters.path(), "/api/players/me/statistics/advanced?format=tournament");
    }

    #[test]
    fn a_bad_part_of_the_address_falls_back_and_is_named() {
        let (filters, problems) = Filters::from_query("?format=sng&gameType=stud&scope=mine&interval=year", TODAY);
        assert_eq!(filters, Filters::default());
        let named: Vec<&str> = problems.iter().map(|problem| problem.filter.as_ref()).collect();
        assert_eq!(named, ["Format", "Game", "Games included", "Trend grouping"]);

        for days in ["0", "91", "7.5", "-3", "seven", "007", "+7", ""] {
            let (filters, problems) = Filters::from_query(&format!("?days={}&format=tournament", days), TODAY);
            assert_eq!(filters.period, Period::Days(30), "{}", days);
            assert_eq!(filters.format, Format::Tournament, "the usable parts are kept");
            assert_eq!(problems.len(), 1);
            assert_eq!(problems[0].filter, "Period");
        }
        let (filters, problems) = Filters::from_query("?days=7&startDate=2026-12-20", TODAY);
        assert_eq!((filters.period, problems[0].filter.as_ref()), (Period::Days(30), "Period"));
        let (filters, problems) = Filters::from_query("?endDate=2026-12-20", TODAY);
        assert_eq!((filters.period, problems[0].filter.as_ref()), (Period::Days(30), "Start date"));
        // A repeated key: the first value, and a note.
        let (filters, problems) = Filters::from_query("?format=tournament&format=cash", TODAY);
        assert_eq!((filters.format, problems[0].filter.as_ref()), (Format::Tournament, "Format"));
    }

    #[test]
    fn date_range_rules() {
        assert_eq!(check_dates("2026-12-29", "2026-12-29", TODAY), Ok(()));
        // The oldest selectable date is today minus 89 days.
        assert_eq!(date_of(TODAY - 89), "2026-10-01");
        assert_eq!(check_dates("2026-10-01", "2026-12-29", TODAY), Ok(()));
        let too_old = check_dates("2026-09-30", "2026-12-29", TODAY).unwrap_err();
        assert_eq!(too_old.filter, "Start date");
        assert!(too_old.text.contains("1 Oct 2026"), "{}", too_old.text);
        let future = check_dates("2026-12-01", "2026-12-30", TODAY).unwrap_err();
        assert_eq!(future.filter, "End date");
        assert_eq!(check_dates("2026-12-20", "2026-12-10", TODAY).unwrap_err().filter, "Start date");
        assert_eq!(check_dates("2026-02-30", "2026-12-10", TODAY).unwrap_err().filter, "Start date");
        assert_eq!(check_dates("2026-12-01", "tomorrow", TODAY).unwrap_err().filter, "End date");
        // A link that was fine when it was made and is now out of range.
        let (filters, problems) = Filters::from_query("?startDate=2026-09-01&endDate=2026-09-30", TODAY);
        assert_eq!(filters.period, Period::Days(30));
        assert_eq!(problems[0].filter, "Start date");
        assert!(problems[0].text.ends_with("The last 30 days are shown."));
    }

    #[test]
    fn null_is_a_dash_and_zero_is_zero() {
        assert_eq!(percent_text(None), "–");
        assert_eq!(percent_text(Some(0.0)), "0%");
        assert_eq!(percent_text(Some(100.0)), "100%");
        assert_eq!(percent_text(Some(16.67)), "16.67%");
        assert_eq!(percent_text(Some(4.5)), "4.5%");
        assert_eq!(ratio_text(None), "–");
        assert_eq!(ratio_text(Some(0.0)), "0");
        assert_eq!(ratio_text(Some(3.0)), "3");
        assert_eq!(ratio_text(Some(1.5)), "1.5");
        assert!(!ratio_text(Some(3.0)).contains('%'));
        assert_eq!(signed_text(54.0), "+54");
        assert_eq!(signed_text(-345.0), "−345");
        assert_eq!(signed_text(0.0), "0");
        assert_eq!(signed_text(-0.0), "0");
        assert_eq!(signed_text(-0.001), "0");
        assert_eq!(signed_text(-34.5), "−34.5");
        assert_eq!(signed_text(1_234_567.25), "+1,234,567.25");
        assert_eq!(signed_rate_text(None), "–");
        assert_eq!(signed_rate_text(Some(-143.75)), "−143.75");
        assert_eq!(signed_rate_text(Some(0.0)), "0");
        assert_eq!(count_text(12_345), "12,345");
        assert_eq!(sample_text(4, 24, "hands"), "4 of 24 hands");
        assert_eq!(sample_text(0, 0, "showdowns"), "no showdowns");
        assert_eq!(compact_text(0.0), "0");
        assert_eq!(compact_text(250.0), "250");
        assert_eq!(compact_text(-2.5), "−2.5");
        assert_eq!(compact_text(12_000.0), "12k");
        assert_eq!(compact_text(-3_400_000.0), "−3.4M");
        assert_eq!(compact_text(7_200_000_000.0), "7.2B");
    }

    #[test]
    fn the_report_as_recorded_from_staging() {
        let report: Report = serde_json::from_value(json!({
            "version": 1, "format": "cash", "gameType": "all", "scope": "standard", "interval": "month",
            "startDate": "2026-10-01", "endDate": "2026-12-29",
            "summary": {"bets": 0, "raises": 1, "calls": 0, "checks": 14, "folds": 0, "handsPlayed": 24, "handsWon": 12,
                "netChips": -345, "netBigBlinds": -34.5, "trackedHands": 24, "vpipHands": 4, "pfrHands": 1, "flopsSeen": 6,
                "showdowns": 6, "showdownWins": 2, "aggressionFactor": null, "aggressionFrequency": 100,
                "handsWonPercent": 50, "bigBlindsPer100": -143.75, "vpip": 16.67, "pfr": 4.17, "wentToShowdown": 100,
                "wonAtShowdown": 33.33},
            "positions": [
                {"position": "BB", "handsPlayed": 12, "handsWon": 11, "netChips": 50, "netBigBlinds": 5, "trackedHands": 12,
                 "vpip": 0, "pfr": 0, "aggressionFactor": null, "aggressionFrequency": null},
                {"position": "BTN/SB", "handsPlayed": 12, "handsWon": 1, "netChips": -395, "netBigBlinds": -39.5,
                 "trackedHands": 12, "vpipHands": 4, "vpip": 33.33}
            ],
            "streets": [
                {"street": "flop", "bets": 0, "raises": 1, "calls": 0, "checks": 4, "folds": 0, "aggressionFactor": null, "aggressionFrequency": 100},
                {"street": "turn", "bets": 0, "raises": 0, "calls": 0, "checks": 5, "folds": 0, "aggressionFactor": null, "aggressionFrequency": null},
                {"street": "river", "bets": 0, "raises": 0, "calls": 0, "checks": 5, "folds": 0, "aggressionFactor": null, "aggressionFrequency": null}
            ],
            "trends": [
                {"startDate": "2026-10-01", "endDate": "2026-10-31", "handsPlayed": 0, "vpip": null, "cumulativeNetChips": 0, "cumulativeNetBigBlinds": 0},
                {"startDate": "2026-12-01", "endDate": "2026-12-29", "handsPlayed": 24, "netChips": -345, "netBigBlinds": -34.5,
                 "vpip": 16.67, "cumulativeNetChips": -345, "cumulativeNetBigBlinds": -34.5}
            ]
        }))
        .unwrap();
        assert_eq!(report.summary.hands_played, 24);
        assert_eq!(report.summary.net_chips, -345.0);
        assert_eq!(report.summary.big_blinds_per_100, Some(-143.75));
        assert_eq!(report.summary.aggression_factor, None);
        assert_eq!(report.summary.aggression_frequency, Some(100.0));
        assert_eq!(report.summary.aggression_sample(), 1);
        assert!(!report.summary.partly_tracked());
        // A real zero stays a zero; a null stays missing.
        assert_eq!(report.positions[0].metrics.vpip, Some(0.0));
        assert_eq!(report.positions[0].metrics.aggression_frequency, None);
        assert_eq!(report.streets.len(), 3);
        assert_eq!(report.streets[0].aggression_sample(), 1);
        assert_eq!(report.trends[0].metrics.vpip, None);
        assert_eq!(report.trends[1].cumulative_net_big_blinds, -34.5);
        assert_eq!(report.day_count(), Some(90));
        assert_eq!(report.selection_words(), "Cash games · Hold'em and Omaha · Games outside clubs");
        assert!(!report.is_tournament());
    }

    #[test]
    fn a_new_account_and_a_newer_server() {
        let empty: Report = serde_json::from_value(json!({
            "format": "cash", "gameType": "all", "scope": "standard", "interval": "day",
            "startDate": "2026-12-29", "endDate": "2026-12-29",
            "summary": {"handsPlayed": 0, "vpip": null, "somethingNew": 4},
            "positions": [], "streets": [], "trends": [], "extra": true
        }))
        .unwrap();
        assert_eq!(empty.summary.hands_played, 0);
        assert_eq!(empty.summary.vpip, None);
        assert_eq!(empty.day_count(), Some(1));
        // Coverage: fewer tracked hands than hands played.
        let partial = Metrics { hands_played: 10, tracked_hands: 7, ..Metrics::default() };
        assert!(partial.partly_tracked());
    }

    #[test]
    fn positions_are_kept_in_response_order() {
        // As the server orders a six-handed selection with older hands:
        // from the button round the table, `Unknown` last. Nothing here
        // may reorder it, also not labels this client has never seen.
        let sent = ["BTN", "SB", "BB", "UTG", "MP", "HJ", "CO", "Unknown"];
        let rows = |labels: &[&str]| -> Vec<PositionRow> {
            serde_json::from_value(json!(labels.iter().map(|label| json!({"position": label, "handsPlayed": 3})).collect::<Vec<_>>())).expect("rows")
        };
        let report = Report { positions: rows(&sent), ..Report::default() };
        assert_eq!(report.positions.iter().map(|row| row.position.as_str()).collect::<Vec<_>>(), sent);
        // An order this client would not have chosen is kept too.
        let odd = ["CO", "BB", "BTN/SB"];
        let report = Report { positions: rows(&odd), ..Report::default() };
        assert_eq!(report.positions.iter().map(|row| row.position.as_str()).collect::<Vec<_>>(), odd);
        assert_eq!(position_words("CO"), "Cutoff");
        assert_eq!(position_words("Unknown"), "Seat layout was not recorded");
    }

    #[test]
    fn a_refusal_names_its_filter() {
        assert_eq!(failure_from(Some(400), Some("INVALID_STATISTICS_QUERY"), Some("period"), None, "x"), Failure::Invalid(Some("period".into())));
        assert_eq!(failure_from(Some(400), Some("INVALID_STATISTICS_QUERY"), Some(" "), None, "x"), Failure::Invalid(None));
        assert_eq!(failure_from(Some(400), None, None, None, "x"), Failure::Invalid(None));
        for (field, label, control) in [
            ("format", "Format", Some("format")),
            ("gameType", "Game", Some("gameType")),
            ("scope", "Games included", Some("scope")),
            ("interval", "Trend grouping", Some("interval")),
            ("startDate", "Start date", Some("startDate")),
            ("endDate", "End date", Some("endDate")),
            ("days", "Period", Some("days")),
            ("period", "Period", Some("days")),
        ] {
            assert_eq!(refused_field(field), (label.to_string(), control), "{}", field);
        }
        // A key this page never sends is shown as quoted text and marks nothing.
        assert_eq!(refused_field("foo"), ("The filter \u{201c}foo\u{201d}".to_string(), None));
        let (label, control) = refused_field("<img src=x onerror=alert(1)>\u{7}\n");
        assert_eq!(control, None);
        assert!(!label.contains('\n') && !label.contains('\u{7}'));
        let (long, _) = refused_field(&"k".repeat(500));
        assert!(long.chars().count() <= 60);
    }

    #[test]
    fn chart_scaling_single_point() {
        let scaled = scale(&[27.0], plot());
        assert_eq!(scaled.points.len(), 1);
        assert_eq!(scaled.points[0].0, 190.0, "one value sits in the middle");
        assert!(scaled.low <= 0.0 && scaled.high >= 27.0);
        assert!(scaled.points[0].1 >= 10.0 && scaled.points[0].1 <= 210.0);
        assert!(scaled.zero_y <= 210.0 && scaled.zero_y > scaled.points[0].1);
    }

    #[test]
    fn chart_scaling_all_zero() {
        let scaled = scale(&[0.0, 0.0, 0.0], plot());
        assert!(scaled.high > scaled.low, "a flat series still has a band");
        assert!(scaled.points.iter().all(|(_, y)| (*y - scaled.zero_y).abs() < 1e-9));
        assert!(scaled.zero_y > 10.0 && scaled.zero_y < 210.0, "the zero line is inside the plot");
        assert!(scaled.points.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
        assert_eq!(scaled.points.first().unwrap().0, 40.0);
        assert_eq!(scaled.points.last().unwrap().0, 340.0);
        // No values at all.
        let none = scale(&[], plot());
        assert!(none.points.is_empty() && none.zero_y.is_finite() && !none.ticks.is_empty());
    }

    #[test]
    fn chart_scaling_negative_only() {
        let scaled = scale(&[-5.0, -34.5, -20.0], plot());
        assert_eq!(scaled.high, 0.0, "zero is the top of the axis");
        assert!(scaled.low <= -34.5);
        assert_eq!(scaled.zero_y, 10.0);
        assert!(scaled.points.iter().all(|(_, y)| *y >= 10.0 && *y <= 210.0));
        // Lower values are drawn lower.
        assert!(scaled.points[1].1 > scaled.points[2].1 && scaled.points[2].1 > scaled.points[0].1);
        assert!(scaled.ticks.iter().any(|(value, _)| *value == 0.0));
    }

    #[test]
    fn chart_scaling_large_and_odd_values() {
        let scaled = scale(&[-1_250_000.0, 0.0, 987_654_321.0], plot());
        assert!(scaled.high >= 987_654_321.0 && scaled.low <= -1_250_000.0);
        assert!(scaled.ticks.len() >= 3 && scaled.ticks.len() <= 8, "{}", scaled.ticks.len());
        assert!(scaled.ticks.iter().any(|(value, _)| *value == 0.0));
        assert!(scaled.points.iter().all(|(x, y)| x.is_finite() && *y >= 10.0 - 1e-6 && *y <= 210.0 + 1e-6));
        assert!(scaled.ticks.windows(2).all(|pair| pair[0].0 < pair[1].0 && pair[0].1 > pair[1].1));
        // Fractions of a big blind.
        let small = scale(&[0.25, -0.5, 0.75], plot());
        assert!(small.high >= 0.75 && small.low <= -0.5 && small.high <= 1.0);
        // Not-a-number never reaches the drawing.
        let odd = scale(&[f64::NAN, 5.0, f64::INFINITY], plot());
        assert!(odd.points.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
    }

    #[test]
    fn time_axis_labels_are_evenly_spaced_and_end_on_the_last_period() {
        assert_eq!(label_indexes(0, 5), Vec::<usize>::new());
        assert_eq!(label_indexes(1, 5), [0]);
        assert_eq!(label_indexes(3, 5), [0, 1, 2]);
        assert_eq!(label_indexes(90, 5), [20, 43, 66, 89]);
        assert_eq!(label_indexes(14, 6), [1, 4, 7, 10, 13]);
        assert_eq!(label_indexes(30, 6), [5, 11, 17, 23, 29]);
        assert_eq!(label_indexes(30, 1), [0, 29]);
        for (count, room) in [(7, 3), (30, 3), (90, 6), (13, 6), (4, 3)] {
            let picked = label_indexes(count, room);
            assert!(picked.len() <= room.max(2) && *picked.last().unwrap() == count - 1, "{:?}", picked);
            let gaps: Vec<usize> = picked.windows(2).map(|pair| pair[1] - pair[0]).collect();
            assert!(gaps.windows(2).all(|pair| pair[0] == pair[1]), "{:?}", picked);
        }
        assert_eq!(period_short("2026-12-05", "2026-12-05"), "5 Dec");
        assert_eq!(period_short("2026-12-28", "2026-12-29"), "28\u{2013}29 Dec");
        assert_eq!(period_short("2026-12-28", "2027-01-03"), "28 Dec\u{2013}3 Jan");
        assert_eq!(period_short("soon", "later"), "soon");
    }

    #[test]
    fn only_the_latest_request_counts() {
        let mut tickets = Tickets::default();
        let first = tickets.take();
        assert!(tickets.is_current(first));
        // A filter change sends a second request before the first answers.
        let second = tickets.take();
        assert!(!tickets.is_current(first), "the late first answer is ignored");
        assert!(tickets.is_current(second));
        // Signing out or leaving the page takes a ticket nobody waits for.
        tickets.take();
        assert!(!tickets.is_current(second));
    }

    #[test]
    fn refreshes_are_at_most_ten_seconds_apart() {
        assert_eq!(refresh_wait_ms(0.0, 10_000.0), 0.0);
        assert_eq!(refresh_wait_ms(0.0, 25_000.0), 0.0);
        assert_eq!(refresh_wait_ms(1_000.0, 4_000.0), 7_000.0);
        assert_eq!(refresh_wait_ms(1_000.0, 1_000.0), 10_000.0);
        // A clock that went backwards never waits longer than the minimum.
        assert_eq!(refresh_wait_ms(50_000.0, 1_000.0), 10_000.0);
    }

    #[test]
    fn answers_and_refusals() {
        assert_eq!(outcome_from(202, Some(2), &json!({"status": "preparing"})), Ok(Outcome::Preparing(2)));
        assert_eq!(outcome_from(202, None, &json!({"status": "preparing"})), Ok(Outcome::Preparing(PREPARING_RETRY_S)));
        assert_eq!(outcome_from(202, Some(0), &json!({})), Ok(Outcome::Preparing(1)));
        assert!(matches!(outcome_from(200, None, &json!({"summary": {"handsPlayed": 1}})), Ok(Outcome::Ready(_))));
        assert!(matches!(outcome_from(200, None, &json!({"nothing": true})), Err(Failure::Other(_))));

        assert_eq!(failure_from(Some(400), Some("INVALID_STATISTICS_QUERY"), None, None, "x"), Failure::Invalid(None));
        assert_eq!(failure_from(Some(401), None, None, None, "x"), Failure::SignedOut);
        assert_eq!(failure_from(Some(429), None, None, Some(17), "x"), Failure::Limited(17));
        assert_eq!(failure_from(Some(429), None, None, None, "x"), Failure::Limited(60));
        assert_eq!(failure_from(Some(429), None, None, Some(0), "x"), Failure::Limited(1));
        assert_eq!(failure_from(Some(503), Some("STATISTICS_UNAVAILABLE"), None, None, "x"), Failure::Unavailable);
        assert_eq!(failure_from(None, None, None, None, "offline"), Failure::Other("offline".to_string()));
    }

    #[test]
    fn hands_won_share_survives_a_report_without_the_percentage() {
        let m = Metrics { hands_played: 7, hands_won: 4, ..Default::default() };
        assert_eq!(m.won_percent(), Some(57.14));
        assert_eq!(Metrics { hands_won_percent: Some(50.0), hands_played: 7, hands_won: 4, ..Default::default() }.won_percent(), Some(50.0));
        assert_eq!(Metrics::default().won_percent(), None);
    }
}
