// The private activity board (`/api/engagement`): a 28-day calendar, this
// week against last week, a streak, an optional weekly goal and recaps.
// None of it touches chips, prizes, XP, cosmetics or rankings, and none of
// it is about another player.
//
// Shapes recorded from the staging server (release fcb515feaebb):
//
// * `GET /engagement` (no query string, or 400) answers `{serverTime,
//   calendar: [{startsAt, hands}] (28 UTC dates, oldest first, today last),
//   currentWeek, previousWeek, recent: {startsAt, endsAt (exclusive),
//   activeDays, hands}, streak: {currentDays, bestDays}, goal: null |
//   {days, remaining, met}, lastHandAt, suggestion, preferences:
//   {weeklyGoalDays, weeklyRecap, nextRecapAt}}`.
// * `POST /engagement/preferences {weeklyGoalDays: 1..7 | null,
//   weeklyRecap: bool}` (both, always) answers the board again.
// * `POST /engagement/recap {}` answers the saved snapshot `{startsAt,
//   endsAt, activeDays, hands, automatic: false}`; the same snapshot again
//   for the rest of that Monday-to-Sunday week. It is also what the inbox
//   item of kind `activity_recap` carries as `detail`.
// * 400 `INVALID_ENGAGEMENT_INPUT`, 409 `NO_RECENT_ACTIVITY`, 409
//   `RECAP_DISABLED`, 429 `RATE_LIMIT_EXCEEDED` with `Retry-After`. The
//   three routes share 30 requests a minute.
//
// One board is kept for the signed-in account and dropped when the session
// changes. It is read when a page that shows it opens (unless it was read
// within the last few seconds), when the server announces progress after a
// settled game (`primo-progress`; not every hand produces one), when the
// page returns to the foreground and when the UTC date changes; never on
// a timer otherwise.
use std::cell::RefCell;

use gloo_events::EventListener;
use gloo_timers::callback::Timeout;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// Window event: the kept board (or the failure to read it) changed.
pub const ACTIVITY_EVENT: &str = "primo-activity";

/// One UTC day, in milliseconds.
pub const DAY_MS: i64 = 86_400_000;
/// Reads asked for by events (a settled hand, the foreground) are at least
/// this far apart: a busy table must not use up the shared minute budget.
const QUIET_MS: f64 = 6_000.0;

/// One UTC date of the calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    pub starts_at: i64,
    pub hands: u32,
}

/// A span of dates; `ends_at` is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Period {
    pub starts_at: i64,
    pub ends_at: i64,
    pub active_days: u32,
    pub hands: u32,
}

impl Period {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            starts_at: value.get("startsAt")?.as_i64()?,
            ends_at: value.get("endsAt")?.as_i64()?,
            active_days: value.get("activeDays")?.as_u64()? as u32,
            hands: value.get("hands")?.as_u64()? as u32,
        })
    }

    /// How many dates the span covers.
    pub fn days(&self) -> i64 {
        ((self.ends_at - self.starts_at) / DAY_MS).max(0)
    }

    /// The last date inside the span (its end is exclusive).
    pub fn last_day(&self) -> i64 {
        self.ends_at - DAY_MS
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Goal {
    pub days: u32,
    pub remaining: u32,
    pub met: bool,
}

/// Where the server suggests going next. Only ever a link: nothing is
/// joined, bought or bet because of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suggestion {
    ExploreTables,
    ReviewHistory,
    ReviewChallenges,
    ViewGoal,
    SetGoal,
    /// A hint this version does not know: shown as nothing.
    Other(String),
}

impl Suggestion {
    fn parse(text: &str) -> Self {
        match text {
            "explore_tables" => Suggestion::ExploreTables,
            "review_history" => Suggestion::ReviewHistory,
            "review_challenges" => Suggestion::ReviewChallenges,
            "view_goal" => Suggestion::ViewGoal,
            "set_goal" => Suggestion::SetGoal,
            other => Suggestion::Other(other.to_string()),
        }
    }

    /// The words of the link, or `None` for a hint to leave out.
    pub fn label(&self) -> Option<&'static str> {
        match self {
            Suggestion::ExploreTables => Some("See the tables in the lobby"),
            Suggestion::ReviewHistory => Some("Look back at your hands"),
            Suggestion::ReviewChallenges => Some("See your challenges"),
            Suggestion::ViewGoal => Some("See your weekly goal"),
            Suggestion::SetGoal => Some("Set a weekly goal"),
            Suggestion::Other(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Preferences {
    /// 1 to 7, or none.
    pub weekly_goal_days: Option<u8>,
    pub weekly_recap: bool,
    /// When the next weekly recap becomes due, if any.
    pub next_recap_at: Option<i64>,
}

/// The board as the server sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct Board {
    pub server_time: i64,
    /// Oldest first; the last one is today (UTC).
    pub calendar: Vec<Day>,
    pub current_week: Period,
    pub previous_week: Period,
    pub recent: Period,
    pub streak_current: u32,
    pub streak_best: u32,
    pub goal: Option<Goal>,
    pub last_hand_at: Option<i64>,
    pub suggestion: Option<Suggestion>,
    pub preferences: Preferences,
    /// This browser's clock when the board arrived.
    pub received_at: f64,
}

impl Board {
    pub fn parse(value: &Value, received_at: f64) -> Option<Self> {
        let calendar = value
            .get("calendar")?
            .as_array()?
            .iter()
            .filter_map(|day| {
                Some(Day { starts_at: day.get("startsAt")?.as_i64()?, hands: day.get("hands")?.as_u64()? as u32 })
            })
            .collect::<Vec<_>>();
        let goal = value.get("goal").filter(|goal| goal.is_object()).and_then(|goal| {
            Some(Goal {
                days: goal.get("days")?.as_u64()? as u32,
                remaining: goal.get("remaining")?.as_u64()? as u32,
                met: goal.get("met")?.as_bool()?,
            })
        });
        let preferences = value.get("preferences").map(|set| Preferences {
            weekly_goal_days: set.get("weeklyGoalDays").and_then(Value::as_u64).filter(|days| (1..=7).contains(days)).map(|days| days as u8),
            weekly_recap: set.get("weeklyRecap").and_then(Value::as_bool).unwrap_or(false),
            next_recap_at: set.get("nextRecapAt").and_then(Value::as_i64),
        });
        Some(Self {
            server_time: value.get("serverTime")?.as_i64()?,
            calendar,
            current_week: Period::parse(value.get("currentWeek")?)?,
            previous_week: Period::parse(value.get("previousWeek")?)?,
            recent: Period::parse(value.get("recent")?)?,
            streak_current: value.pointer("/streak/currentDays").and_then(Value::as_u64).unwrap_or(0) as u32,
            streak_best: value.pointer("/streak/bestDays").and_then(Value::as_u64).unwrap_or(0) as u32,
            goal,
            last_hand_at: value.get("lastHandAt").and_then(Value::as_i64),
            suggestion: value.get("suggestion").and_then(Value::as_str).map(Suggestion::parse),
            preferences: preferences.unwrap_or_default(),
            received_at,
        })
    }

    /// The server's clock now: its time when it answered plus the time
    /// that has passed here since. This browser's own date is never used.
    pub fn server_now(&self, local_now: f64) -> i64 {
        self.server_time + (local_now - self.received_at).max(0.0) as i64
    }

    /// The start of the UTC date after the one the board was made on: when
    /// the calendar moves on and the board has to be read again.
    pub fn next_date(&self) -> i64 {
        (self.server_time.div_euclid(DAY_MS) + 1) * DAY_MS
    }

    /// Today's entry (the last of the calendar).
    pub fn today(&self) -> Option<Day> {
        self.calendar.last().copied()
    }

    /// How many dates of this week have passed, today included (1 to 7).
    pub fn week_day_number(&self) -> i64 {
        ((self.server_time - self.current_week.starts_at).div_euclid(DAY_MS) + 1).clamp(1, 7)
    }

    /// This week against last week, in words. Last week is complete and
    /// this week is not, so the sentence says how far into the week it is
    /// instead of calling an unfinished week "behind".
    pub fn comparison(&self) -> String {
        let (now, before) = (self.current_week, self.previous_week);
        let so_far = match self.week_day_number() {
            7 => "This week".to_string(),
            passed => format!("{} into this week", days_text(passed as u32)),
        };
        match (now.active_days, before.active_days) {
            (0, 0) => "No hands this week or last week.".to_string(),
            (0, last) => format!("{}: no hands yet. Last week you played on {}.", so_far, days_text(last)),
            (this, 0) => format!("{}: you have played on {}. Last week you did not play.", so_far, days_text(this)),
            (this, last) if this > last => {
                format!("{}: {} played, already more than last week's {}.", so_far, days_text(this), last)
            }
            (this, last) if this == last => format!("{}: {} played, the same as all of last week.", so_far, days_text(this)),
            (this, last) => format!("{}: {} played. Last week it was {} in all.", so_far, days_text(this), last),
        }
    }
}

/// "1 day" / "3 days".
pub fn days_text(days: u32) -> String {
    format!("{} {}", days, if days == 1 { "day" } else { "days" })
}

/// "1 hand" / "12 hands".
pub fn hands_text(hands: u32) -> String {
    format!("{} {}", crate::utils::format::chips(i64::from(hands)), if hands == 1 { "hand" } else { "hands" })
}

/// "Mon 28 Dec" for a Unix-millisecond time, in UTC.
pub fn date_text(millis: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .map(|moment| moment.format("%a %-d %b").to_string())
        .unwrap_or_default()
}

/// "28 Dec" for a Unix-millisecond time, in UTC.
pub fn short_date(millis: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .map(|moment| moment.format("%-d %b").to_string())
        .unwrap_or_default()
}

/// A saved recap: the snapshot of a seven-date span. Also the `detail` of
/// an `activity_recap` inbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recap {
    pub period: Period,
    /// True for the weekly delivery, false for one the player saved.
    pub automatic: bool,
}

impl Recap {
    pub fn parse(value: &Value) -> Option<Self> {
        Some(Self { period: Period::parse(value)?, automatic: value.get("automatic").and_then(Value::as_bool).unwrap_or(false) })
    }

    /// "28 Dec to 3 Jan: you played 12 hands on 3 of 7 days."
    pub fn sentence(&self) -> String {
        let span = self.period;
        format!(
            "{} to {} (UTC): you played {} on {} of {}.",
            short_date(span.starts_at),
            short_date(span.last_day()),
            hands_text(span.hands),
            span.active_days,
            days_text(span.days() as u32),
        )
    }
}

/// Why a request was refused, sorted by what the player can do about it.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// 400 `INVALID_ENGAGEMENT_INPUT`: this app sent something the server
    /// does not take. Nothing the player typed.
    Invalid,
    /// 409 `NO_RECENT_ACTIVITY`.
    NoRecentActivity,
    /// 409 `RECAP_DISABLED`: progression notifications are off.
    RecapDisabled,
    /// 429, with the seconds to wait when the server said.
    Busy(Option<u64>),
    /// 401: the session is over (the API layer has already handled it).
    SignedOut,
    /// A launch-control refusal, with its sentence.
    Paused(&'static str),
    /// No answer came back.
    Unreachable,
    Other(String),
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Refusal::Invalid => "The server did not accept this request as this app sent it. Nothing was changed. Reload the page and try again.".to_string(),
            Refusal::NoRecentActivity => "There is nothing to save yet: no hand of yours was completed today or in the six days before.".to_string(),
            Refusal::RecapDisabled => "Recaps are saved to your notifications, and you have switched progress notifications off. Switch them back on in your notification settings to save one. Everything on this page stays available.".to_string(),
            Refusal::Busy(Some(seconds)) => format!("Too many activity requests in a short time. Try again in {} seconds.", seconds.max(&1)),
            Refusal::Busy(None) => "Too many activity requests in a short time. Try again in a minute.".to_string(),
            Refusal::SignedOut => "Your session has ended. Sign in again.".to_string(),
            Refusal::Paused(text) => (*text).to_string(),
            Refusal::Unreachable => "No answer came back from the server. Check your connection and try again.".to_string(),
            Refusal::Other(message) => message.clone(),
        }
    }
}

/// Sort a failed request (pure: what the error carried goes in).
pub fn refusal_from(code: Option<&str>, status: Option<u16>, retry_after: Option<u64>, message: &str) -> Refusal {
    match (code, status) {
        (Some("INVALID_ENGAGEMENT_INPUT"), _) => Refusal::Invalid,
        (Some("NO_RECENT_ACTIVITY"), _) => Refusal::NoRecentActivity,
        (Some("RECAP_DISABLED"), _) => Refusal::RecapDisabled,
        (Some("RATE_LIMIT_EXCEEDED"), _) | (_, Some(429)) => Refusal::Busy(retry_after),
        (_, Some(401)) => Refusal::SignedOut,
        (Some(code), _) if crate::services::status_service::explain(code).is_some() => {
            Refusal::Paused(crate::services::status_service::explain(code).unwrap_or_default())
        }
        (None, None) => Refusal::Unreachable,
        _ => Refusal::Other(message.to_string()),
    }
}

fn refusal(error: &PokerError) -> Refusal {
    let message = match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    };
    let code = api::error_code(error);
    let sorted = refusal_from(code.as_deref(), api::error_status(error), api::retry_after_seconds(error), &message);
    if matches!(sorted, Refusal::Paused(_)) {
        if let Some(code) = &code {
            crate::services::status_service::rejected(code);
        }
    }
    sorted
}

/// The body of the preferences request: always both members.
pub fn preferences_body(weekly_goal_days: Option<u8>, weekly_recap: bool) -> Value {
    json!({ "weeklyGoalDays": weekly_goal_days.filter(|days| (1..=7).contains(days)), "weeklyRecap": weekly_recap })
}

// ---------------------------------------------------------------------------
// The shared store
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    board: Option<Board>,
    /// Why the last read failed, while no newer one has succeeded.
    failed: Option<Refusal>,
    account: Option<String>,
    loading: bool,
    again: bool,
    last_read: f64,
    /// Something happened that the kept board does not show yet.
    stale: bool,
    /// How many components on screen are showing the board.
    watchers: u32,
    /// Bumped whenever a timer is replaced, so an old one does nothing.
    timer: u32,
    /// Bumped for every finished hand, so only the latest one's timers read.
    hand: u32,
    watching: bool,
}

impl Store {
    /// Drop everything when the account changes. True when it did.
    fn claim(&mut self, account: Option<String>) -> bool {
        if self.account == account {
            return false;
        }
        self.account = account;
        self.board = None;
        self.failed = None;
        self.stale = false;
        self.timer = self.timer.wrapping_add(1);
        self.hand = self.hand.wrapping_add(1);
        true
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

fn store<R>(work: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|store| work(&mut store.borrow_mut()))
}

fn account() -> Option<String> {
    use crate::services::auth_service;
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// The kept board of the signed-in player, if one has been read.
pub fn board() -> Option<Board> {
    watch();
    let owner = account();
    store(|store| {
        store.claim(owner);
        store.board.clone()
    })
}

/// Why the board could not be read, when the last read failed.
pub fn failure() -> Option<Refusal> {
    store(|store| store.failed.clone())
}

/// True while a read is in flight.
pub fn loading() -> bool {
    store(|store| store.loading)
}

/// A component started (`true`) or stopped (`false`) showing the board.
/// While none does, events only mark the board out of date.
pub fn watched(on: bool) {
    watch();
    // The server sends no signal for every settled hand (only for a level,
    // badge or challenge), so arriving on a page that shows the board, for
    // instance back in the lobby from a table, reads it again unless it
    // was read a moment ago.
    let age = now();
    let wanted = store(|store| {
        store.watchers = if on { store.watchers + 1 } else { store.watchers.saturating_sub(1) };
        on && (store.board.is_none() || store.stale || age - store.last_read > QUIET_MS)
    });
    if on && (wanted || board().is_none()) {
        refresh();
    }
}

/// Read the board now (one read at a time; a call during a read asks for
/// one more after it).
pub fn refresh() {
    watch();
    let Some(owner) = account() else {
        if store(|store| store.claim(None)) {
            api::notify(ACTIVITY_EVENT);
        }
        return;
    };
    let start = store(|store| {
        store.claim(Some(owner.clone()));
        if store.loading {
            store.again = true;
            return false;
        }
        store.loading = true;
        store.stale = false;
        store.last_read = now();
        true
    });
    if !start {
        return;
    }
    api::notify(ACTIVITY_EVENT);
    spawn_local(async move {
        let answer = api::get::<Value>("/api/engagement", Auth::Bearer).await;
        let again = store(|store| {
            store.loading = false;
            if store.account.as_deref() == Some(owner.as_str()) {
                match &answer {
                    Ok(value) => match Board::parse(value, now()) {
                        Some(board) => {
                            store.board = Some(board);
                            store.failed = None;
                        }
                        None => store.failed = Some(Refusal::Other("The server sent an activity board this app could not read.".to_string())),
                    },
                    Err(error) => store.failed = Some(refusal(error)),
                }
            }
            // Something happened while this read was under way (its answer
            // may not show it yet): one more read, after the quiet time.
            std::mem::take(&mut store.again) || store.stale
        });
        arm();
        api::notify(ACTIVITY_EVENT);
        if again {
            soon();
        }
    });
}

/// The table page's window event for a finished hand (a plain event, once
/// per hand): the same string as `protocol::HAND_COMPLETE_EVENT`.
const HAND_COMPLETE_EVENT: &str = "primo-hand-complete";
/// Wait before the first read after a finished hand, and before the one
/// retry when that read did not show the hand.
const HAND_DELAY_MS: u32 = 1_500;
const HAND_RETRY_MS: u32 = 4_000;

/// True when a board read after a hand does not show that hand yet.
fn hand_missing(before: Option<i64>, after: Option<i64>) -> bool {
    match (before, after) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(before), Some(after)) => after <= before,
    }
}

fn last_hand() -> Option<i64> {
    board().and_then(|board| board.last_hand_at)
}

fn after_hand() {
    let visible = web_sys::window().and_then(|window| window.document()).map(|document| !document.hidden()).unwrap_or(true);
    let ticket = store(|store| {
        store.stale = true;
        store.hand = store.hand.wrapping_add(1);
        (store.watchers > 0).then_some(store.hand)
    });
    let Some(ticket) = ticket else { return };
    if !visible || account().is_none() {
        return;
    }
    let before = last_hand();
    Timeout::new(HAND_DELAY_MS, move || {
        // A later hand has its own timer.
        if store(|store| store.hand != ticket || store.watchers == 0) {
            return;
        }
        refresh();
        Timeout::new(HAND_RETRY_MS, move || {
            if store(|store| store.hand == ticket && store.watchers > 0) && hand_missing(before, last_hand()) {
                refresh();
            }
        })
        .forget();
    })
    .forget();
}

/// Something may have changed (a hand settled, the page came back): read
/// again if the board is on screen, but not more often than `QUIET_MS`;
/// otherwise remember that it is out of date.
pub fn soon() {
    let (watched, wait) = store(|store| {
        store.stale = true;
        (store.watchers > 0, QUIET_MS - (now() - store.last_read))
    });
    if !watched || account().is_none() {
        return;
    }
    if wait <= 0.0 {
        refresh();
        return;
    }
    let ticket = store(|store| {
        store.timer = store.timer.wrapping_add(1);
        store.timer
    });
    Timeout::new(wait as u32 + 50, move || {
        if store(|store| store.timer == ticket && store.stale) {
            refresh();
        } else if store(|store| store.timer == ticket) {
            arm();
        }
    })
    .forget();
}

/// Set the timer for the next UTC date, by the server's clock.
fn arm() {
    let Some(wait) = store(|store| {
        let board = store.board.as_ref()?;
        Some((board.next_date() - board.server_now(now())).max(0))
    }) else {
        return;
    };
    let ticket = store(|store| {
        store.timer = store.timer.wrapping_add(1);
        store.timer
    });
    // A little after midnight, and never longer than a timer can be trusted with.
    let wait = (wait + 2_000).min(6 * 3_600_000) as u32;
    Timeout::new(wait, move || {
        if store(|store| store.timer == ticket) {
            let due = store(|store| store.board.as_ref().is_some_and(|board| board.server_now(now()) >= board.next_date()));
            if due {
                soon();
            } else {
                arm();
            }
        }
    })
    .forget();
}

fn watch() {
    if store(|store| std::mem::replace(&mut store.watching, true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    EventListener::new(&window, api::SESSION_EVENT, |_| {
        let owner = account();
        if store(|store| store.claim(owner.clone())) {
            api::notify(ACTIVITY_EVENT);
            if owner.is_some() && store(|store| store.watchers > 0) {
                refresh();
            }
        }
    })
    .forget();
    // A hand or tournament settled.
    EventListener::new(&window, crate::services::progression_service::PROGRESS_EVENT, |_| soon()).forget();
    // A hand finished at a table this player sits at or watches. Ordinary
    // hands have no progress frame, and the hand may not be published yet:
    // read after a short delay, and once more if that read did not show it.
    EventListener::new(&window, HAND_COMPLETE_EVENT, |_| after_hand()).forget();
    // Back in the foreground: a date may have passed while timers slept.
    EventListener::new(&window, "focus", |_| soon()).forget();
    if let Some(document) = window.document() {
        let seen = document.clone();
        EventListener::new(&document, "visibilitychange", move |_| {
            if !seen.hidden() {
                soon();
            }
        })
        .forget();
    }
}

/// Save both settings. The kept board is replaced by the server's answer.
pub async fn save_preferences(weekly_goal_days: Option<u8>, weekly_recap: bool) -> Result<Board, Refusal> {
    let owner = account();
    let body = preferences_body(weekly_goal_days, weekly_recap);
    let value = api::post::<Value, Value>("/api/engagement/preferences", &body, Auth::Bearer).await.map_err(|error| refusal(&error))?;
    let board = Board::parse(&value, now()).ok_or_else(|| Refusal::Other("The server sent an answer this app could not read.".to_string()))?;
    store(|store| {
        if store.account == owner {
            store.board = Some(board.clone());
            store.failed = None;
        }
    });
    arm();
    api::notify(ACTIVITY_EVENT);
    Ok(board)
}

/// Save a recap of today and the six dates before to the inbox. Saving
/// again in the same week answers the first snapshot. This never opts the
/// player into weekly recaps.
pub async fn save_recap() -> Result<Recap, Refusal> {
    let value = api::post::<Value, Value>("/api/engagement/recap", &json!({}), Auth::Bearer).await.map_err(|error| refusal(&error))?;
    Recap::parse(&value).ok_or_else(|| Refusal::Other("The server sent an answer this app could not read.".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(server_time: i64) -> Value {
        // Monday 28 Dec 2026 00:00 UTC.
        let monday = 1_798_416_000_000_i64;
        let first = monday - 25 * DAY_MS;
        let calendar: Vec<Value> = (0..28).map(|day| json!({"startsAt": first + day * DAY_MS, "hands": if day >= 25 { day - 24 } else { 0 }})).collect();
        json!({
            "serverTime": server_time,
            "calendar": calendar,
            "currentWeek": {"startsAt": monday, "endsAt": monday + 7 * DAY_MS, "activeDays": 3, "hands": 6},
            "previousWeek": {"startsAt": monday - 7 * DAY_MS, "endsAt": monday, "activeDays": 2, "hands": 9},
            "recent": {"startsAt": first, "endsAt": first + 28 * DAY_MS, "activeDays": 5, "hands": 15},
            "streak": {"currentDays": 3, "bestDays": 3},
            "goal": {"days": 4, "remaining": 1, "met": false},
            "lastHandAt": server_time - 60_000,
            "suggestion": "view_goal",
            "preferences": {"weeklyGoalDays": 4, "weeklyRecap": true, "nextRecapAt": monday + 7 * DAY_MS}
        })
    }

    #[test]
    fn reads_the_documented_board() {
        let monday = 1_798_416_000_000_i64;
        let board = Board::parse(&sample(monday + 2 * DAY_MS + 3_600_000), 5_000.0).expect("board");
        assert_eq!(board.calendar.len(), 28);
        assert_eq!(board.today(), Some(Day { starts_at: monday + 2 * DAY_MS, hands: 3 }));
        assert_eq!(board.current_week.active_days, 3);
        assert_eq!(board.previous_week.hands, 9);
        assert_eq!(board.goal, Some(Goal { days: 4, remaining: 1, met: false }));
        assert_eq!(board.suggestion, Some(Suggestion::ViewGoal));
        assert_eq!(board.preferences, Preferences { weekly_goal_days: Some(4), weekly_recap: true, next_recap_at: Some(monday + 7 * DAY_MS) });
        assert_eq!((board.streak_current, board.streak_best), (3, 3));
    }

    #[test]
    fn a_new_player_has_no_goal_and_no_recap() {
        let mut value = sample(1_798_500_000_000);
        value["goal"] = Value::Null;
        value["lastHandAt"] = Value::Null;
        value["preferences"] = json!({"weeklyGoalDays": null, "weeklyRecap": false, "nextRecapAt": null});
        let board = Board::parse(&value, 0.0).expect("board");
        assert_eq!(board.goal, None);
        assert_eq!(board.last_hand_at, None);
        assert_eq!(board.preferences, Preferences::default());
    }

    #[test]
    fn the_date_boundary_follows_the_servers_clock() {
        let monday = 1_798_416_000_000_i64;
        // The board arrived when this browser's clock said 5 000; an hour
        // before the server's midnight.
        let board = Board::parse(&sample(monday + 3 * DAY_MS - 3_600_000), 5_000.0).expect("board");
        assert_eq!(board.next_date(), monday + 3 * DAY_MS);
        assert_eq!(board.server_now(5_000.0 + 1_800_000.0), monday + 3 * DAY_MS - 1_800_000);
        assert!(board.server_now(5_000.0 + 3_600_000.0) >= board.next_date());
        // A clock that went backwards here never moves the server's back.
        assert_eq!(board.server_now(0.0), board.server_time);
    }

    #[test]
    fn the_comparison_says_how_far_into_the_week_it_is() {
        let monday = 1_798_416_000_000_i64;
        let board = Board::parse(&sample(monday + 2 * DAY_MS + 1), 0.0).expect("board");
        assert_eq!(board.week_day_number(), 3);
        assert_eq!(board.comparison(), "3 days into this week: 3 days played, already more than last week's 2.");
        let mut value = sample(monday + 1);
        value["currentWeek"]["activeDays"] = json!(0);
        let board = Board::parse(&value, 0.0).expect("board");
        assert_eq!(board.comparison(), "1 day into this week: no hands yet. Last week you played on 2 days.");
        let mut value = sample(monday + 6 * DAY_MS + 5);
        value["currentWeek"]["activeDays"] = json!(1);
        let board = Board::parse(&value, 0.0).expect("board");
        assert_eq!(board.comparison(), "This week: 1 day played. Last week it was 2 in all.");
    }

    #[test]
    fn the_preferences_body_always_has_both_members() {
        assert_eq!(preferences_body(None, false), json!({"weeklyGoalDays": null, "weeklyRecap": false}));
        assert_eq!(preferences_body(Some(3), true), json!({"weeklyGoalDays": 3, "weeklyRecap": true}));
        // Out of range never leaves this app.
        assert_eq!(preferences_body(Some(9), true), json!({"weeklyGoalDays": null, "weeklyRecap": true}));
        assert_eq!(preferences_body(Some(0), false).as_object().map(|body| body.len()), Some(2));
    }

    #[test]
    fn a_recap_is_one_sentence_from_its_four_fields() {
        let monday = 1_798_416_000_000_i64;
        let recap = Recap::parse(&json!({"startsAt": monday - 4 * DAY_MS, "endsAt": monday + 3 * DAY_MS, "activeDays": 3, "hands": 1200, "automatic": true})).expect("recap");
        assert!(recap.automatic);
        assert_eq!(recap.sentence(), "24 Dec to 30 Dec (UTC): you played 1,200 hands on 3 of 7 days.");
        let one = Recap::parse(&json!({"startsAt": monday, "endsAt": monday + 7 * DAY_MS, "activeDays": 1, "hands": 1})).expect("recap");
        assert!(!one.automatic);
        assert_eq!(one.sentence(), "28 Dec to 3 Jan (UTC): you played 1 hand on 1 of 7 days.");
        assert_eq!(Recap::parse(&json!({"hands": 3})), None);
    }

    #[test]
    fn every_documented_error_is_sorted() {
        assert_eq!(refusal_from(Some("INVALID_ENGAGEMENT_INPUT"), Some(400), None, "x"), Refusal::Invalid);
        assert_eq!(refusal_from(Some("NO_RECENT_ACTIVITY"), Some(409), None, "x"), Refusal::NoRecentActivity);
        assert_eq!(refusal_from(Some("RECAP_DISABLED"), Some(409), None, "x"), Refusal::RecapDisabled);
        assert_eq!(refusal_from(Some("RATE_LIMIT_EXCEEDED"), Some(429), Some(41), "x"), Refusal::Busy(Some(41)));
        assert_eq!(refusal_from(None, Some(429), None, "x"), Refusal::Busy(None));
        assert_eq!(refusal_from(Some("401"), Some(401), None, "x"), Refusal::SignedOut);
        assert!(matches!(refusal_from(Some("MAINTENANCE"), Some(503), None, "x"), Refusal::Paused(_)));
        assert_eq!(refusal_from(None, None, None, "x"), Refusal::Unreachable);
        assert_eq!(refusal_from(Some("ODD"), Some(500), None, "as sent"), Refusal::Other("as sent".to_string()));
        assert!(Refusal::Busy(Some(41)).text().contains("41 seconds"));
        assert!(Refusal::RecapDisabled.text().contains("stays available"));
        for refusal in [Refusal::Invalid, Refusal::NoRecentActivity, Refusal::RecapDisabled, Refusal::Busy(None), Refusal::SignedOut, Refusal::Unreachable] {
            assert!(!refusal.text().is_empty() && !refusal.text().contains('$'));
        }
    }

    #[test]
    fn the_board_is_dropped_when_the_account_changes() {
        let mut store = Store::default();
        assert!(store.claim(Some("a".to_string())));
        store.board = Board::parse(&sample(1_798_500_000_000), 0.0);
        store.failed = Some(Refusal::Unreachable);
        assert!(!store.claim(Some("a".to_string())));
        assert!(store.board.is_some());
        assert!(store.claim(None));
        assert!(store.board.is_none() && store.failed.is_none());
        store.board = Board::parse(&sample(1_798_500_000_000), 0.0);
        assert!(store.claim(Some("b".to_string())));
        assert!(store.board.is_none());
    }

    #[test]
    fn a_read_after_a_hand_is_repeated_only_when_the_hand_is_not_shown() {
        assert_eq!(HAND_COMPLETE_EVENT, crate::services::protocol::HAND_COMPLETE_EVENT);
        assert!(hand_missing(None, None));
        assert!(hand_missing(Some(5), Some(5)));
        assert!(!hand_missing(Some(5), Some(6)));
        assert!(!hand_missing(None, Some(6)));
    }
}
