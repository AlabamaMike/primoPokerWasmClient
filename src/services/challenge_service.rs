// Challenges and cosmetic rewards:
//
// * `GET /api/challenges` (public): `{version, objectives, cosmetics,
//   milestones}`. An objective is `{id, period: "daily" | "weekly" |
//   "seasonal", name, description, metric, target, rewardId, startsAt,
//   endsAt}` (Unix milliseconds, start inclusive, end exclusive). A
//   cosmetic is `{id, slot: "title" | "frame", name, colors?: [hex, hex]}`.
//   A milestone is `{stars, rewardId}`.
// * `GET /api/players/me/challenges`: `{version, stars, nextMilestone:
//   {stars, rewardId} | null, inventory: [{id, unlockedAt}], objectives}`
//   with `current`, `remaining` and `completedAt` added to each objective.
// * `GET /api/profiles/me` carries `equippedCosmetics: {title, frame}` (ids
//   or null); so do the public profile (`GET /api/profiles/{id}`, 404 for a
//   private, missing or deleted one) and the public directory.
// * `PUT /api/profiles/me/cosmetics` with `{title, frame}` replaces BOTH
//   slots and answers `{equippedCosmetics}`. Refusals: 400
//   `INVALID_COSMETICS`, 404 `PROFILE_NOT_FOUND`, 409 `COSMETIC_LOCKED`
//   (both slots unchanged), 503.
//
// Rules this file keeps:
// * There is no claim step. Stars are a permanent count of completions and
//   nothing else: nothing here calls them a currency or ties them to XP,
//   chips or standings.
// * An occurrence of an objective is the pair `(id, startsAt)`.
// * The private board is the authority; a notification only says "read it
//   again". The board and inventory belong to one account and are dropped
//   on sign-out and when another account signs in.
// * The catalog carries the current windows, so it is kept only until the
//   first of them ends.
// * A cosmetic id this catalog does not know (a newer server) resolves to
//   nothing: the default appearance, never an error.
// * Frame colours come from the server; only strict `#rrggbb` goes into a
//   style, anything else means no frame.
// * What other players wear is looked up at most once per player per
//   session (`equipped_of`), never per seat per hand, and never holds up
//   rendering.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use futures::channel::oneshot;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// Fired on `window` when the signed-in player's board may have changed
/// (a hand or tournament settled, a notification arrived, a window rolled
/// over, the account changed). Whoever shows the board reads it again with
/// `board()`.
pub const CHALLENGES_EVENT: &str = "primo-challenges";

/// Fired on `window` (a plain event, no detail) when something that
/// decides how a player looks became known or changed: the catalog was
/// read, a lookup of `equipped_of` resolved, the signed-in player changed
/// what they wear, or the session changed. Ask `equipped_of` /
/// `cosmetic` again; both answer from memory.
pub const COSMETICS_EVENT: &str = "primo-cosmetics";

/// A kept board younger than this is reused without a request, unless
/// `announce()` said it is out of date (milliseconds).
pub const FRESH_MS: f64 = 3_000.0;

/// A lookup that failed for a reason other than "no public profile" may be
/// tried once more, this long after the failure (milliseconds).
pub const LOOKUP_RETRY_MS: f64 = 60_000.0;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

fn millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_f64().filter(|time| time.is_finite() && *time > 0.0))
}

fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_u64().or_else(|| number.as_f64().map(|n| n.max(0.0) as u64)).unwrap_or(0),
        _ => 0,
    })
}

fn optional_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) if !text.trim().is_empty() => Some(text),
        _ => None,
    })
}

/// A list whose unreadable members are skipped rather than failing the read.
fn lenient<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(deserializer: D) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Array(items) => items.into_iter().filter_map(|item| serde_json::from_value(item).ok()).collect(),
        _ => Vec::new(),
    })
}

/// Where a cosmetic is worn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// A line of text shown with the player's name.
    Title,
    /// A ring around the avatar.
    Frame,
}

impl Slot {
    /// "title" / "frame": the member name in the API, and the word for
    /// sentences.
    pub fn key(self) -> &'static str {
        match self {
            Slot::Title => "title",
            Slot::Frame => "frame",
        }
    }
}

/// True for exactly `#rrggbb`.
pub fn is_hex_colour(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Something a player can wear. Deserializing fails (and the cosmetic is
/// skipped) for a slot this client does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cosmetic {
    pub id: String,
    pub slot: Slot,
    /// The catalog's display name; also the accessible label.
    pub name: String,
    /// A frame's two colours in order, each strict `#rrggbb`. `None` for a
    /// title, and for a frame whose colours did not validate.
    pub colors: Option<(String, String)>,
}

impl<'de> Deserialize<'de> for Cosmetic {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = Value::deserialize(deserializer)?;
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty());
        let id = text("id").ok_or_else(|| D::Error::custom("cosmetic without id"))?.to_string();
        let slot = match text("slot") {
            Some("title") => Slot::Title,
            Some("frame") => Slot::Frame,
            _ => return Err(D::Error::custom("unknown cosmetic slot")),
        };
        let colors = value.get("colors").and_then(Value::as_array).and_then(|colors| match colors.as_slice() {
            [Value::String(first), Value::String(second)] if is_hex_colour(first) && is_hex_colour(second) => {
                Some((first.clone(), second.clone()))
            }
            _ => None,
        });
        Ok(Cosmetic {
            name: text("name").unwrap_or(&id).to_string(),
            id,
            slot,
            colors: colors.filter(|_| slot == Slot::Frame),
        })
    }
}

impl Cosmetic {
    /// The inline style of a frame: two custom properties the stylesheet
    /// turns into a linear gradient. `None` when this is no frame or its
    /// colours did not validate, which means: draw no frame.
    pub fn frame_style(&self) -> Option<String> {
        let (first, second) = self.colors.as_ref().filter(|_| self.slot == Slot::Frame)?;
        // Checked again here so that no path can put other text in a style.
        (is_hex_colour(first) && is_hex_colour(second)).then(|| format!("--cz-a:{};--cz-b:{}", first, second))
    }

    /// "Ember frame" / "Table Regular title".
    pub fn label(&self) -> String {
        format!("{} {}", self.name, self.slot.key())
    }
}

/// One objective in its current window. The catalog's copies have no
/// progress (`current` 0, `completed_at` None).
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Objective {
    #[serde(default)]
    pub id: String,
    /// `daily`, `weekly` or `seasonal`.
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub metric: String,
    #[serde(default, deserialize_with = "count")]
    pub target: u64,
    #[serde(default, deserialize_with = "optional_text")]
    pub reward_id: Option<String>,
    /// Unix milliseconds, inclusive.
    #[serde(default, deserialize_with = "millis")]
    pub starts_at: Option<f64>,
    /// Unix milliseconds, exclusive.
    #[serde(default, deserialize_with = "millis")]
    pub ends_at: Option<f64>,
    #[serde(default, deserialize_with = "count")]
    pub current: u64,
    #[serde(default, deserialize_with = "count")]
    pub remaining: u64,
    /// `None` while work remains.
    #[serde(default, deserialize_with = "millis")]
    pub completed_at: Option<f64>,
}

impl Objective {
    /// What identifies this occurrence: the objective and the start of its
    /// window. The same objective next week is another occurrence.
    pub fn key(&self) -> (String, i64) {
        occurrence_key(&self.id, self.starts_at.unwrap_or(0.0))
    }

    pub fn is_complete(&self) -> bool {
        self.completed_at.is_some()
    }

    /// Progress for the bar, 0 to 100, never more. A completed objective is
    /// 100 whatever the counts say.
    pub fn percent(&self) -> u32 {
        if self.is_complete() {
            return 100;
        }
        if self.target == 0 {
            return 0;
        }
        ((self.current.min(self.target) as f64 / self.target as f64) * 100.0).floor() as u32
    }

    /// The count for display: the raw count, which carries on past the
    /// target ("105 of 100"); only the bar stops at 100%. A completed
    /// objective never shows less than its target.
    pub fn shown(&self) -> u64 {
        if self.is_complete() {
            self.current.max(self.target)
        } else {
            self.current
        }
    }

    /// "1 of 10"; past the target, "105 of 100".
    pub fn count_text(&self) -> String {
        format!("{} of {}", crate::utils::format::chips(self.shown() as i64), crate::utils::format::chips(self.target as i64))
    }

    /// True once the window has ended at `now` (the end is exclusive).
    pub fn ended(&self, now: f64) -> bool {
        self.ends_at.is_some_and(|end| now >= end)
    }
}

/// The key of an occurrence as a notification names it (`{id, startsAt}`).
pub fn occurrence_key(id: &str, starts_at: f64) -> (String, i64) {
    (id.to_string(), starts_at as i64)
}

/// A cosmetic unlocked by a number of stars.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Milestone {
    #[serde(default, deserialize_with = "count")]
    pub stars: u64,
    #[serde(default)]
    pub reward_id: String,
}

/// The public menu: what can be done now and what it earns.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    #[serde(default, deserialize_with = "count")]
    pub version: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub objectives: Vec<Objective>,
    #[serde(default, deserialize_with = "lenient")]
    pub cosmetics: Vec<Cosmetic>,
    #[serde(default, deserialize_with = "lenient")]
    pub milestones: Vec<Milestone>,
}

impl Catalog {
    /// The cosmetic with this id; `None` for an id this catalog does not
    /// have (show the default appearance then).
    pub fn cosmetic(&self, id: &str) -> Option<&Cosmetic> {
        self.cosmetics.iter().find(|cosmetic| cosmetic.id == id)
    }

    /// The cosmetic with this id when it is worn in `slot`.
    pub fn cosmetic_in(&self, slot: Slot, id: &str) -> Option<&Cosmetic> {
        self.cosmetic(id).filter(|cosmetic| cosmetic.slot == slot)
    }

    pub fn objective(&self, id: &str) -> Option<&Objective> {
        self.objectives.iter().find(|objective| objective.id == id)
    }

    /// How a cosmetic is earned, as a short phrase: the objective that
    /// awards it, or the stars of its milestone.
    pub fn source_of(&self, cosmetic_id: &str) -> Option<String> {
        if let Some(objective) = self.objectives.iter().find(|objective| objective.reward_id.as_deref() == Some(cosmetic_id)) {
            return Some(format!("{} challenge \"{}\"", period_label(&objective.period), objective.name));
        }
        self.milestones
            .iter()
            .find(|milestone| milestone.reward_id == cosmetic_id)
            .map(|milestone| format!("{} stars", milestone.stars))
    }

    /// The first moment any window of this catalog ends.
    pub fn first_end(&self) -> Option<f64> {
        first_end(&self.objectives)
    }
}

fn first_end(objectives: &[Objective]) -> Option<f64> {
    objectives.iter().filter_map(|objective| objective.ends_at).fold(None, |least: Option<f64>, end| {
        Some(least.map_or(end, |least| least.min(end)))
    })
}

/// An owned cosmetic.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Owned {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "millis")]
    pub unlocked_at: Option<f64>,
}

/// The signed-in player's progress, stars and collection.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    #[serde(default, deserialize_with = "count")]
    pub version: u64,
    /// Completions so far, for good. Not a balance: nothing can be done
    /// with them.
    #[serde(default, deserialize_with = "count")]
    pub stars: u64,
    /// `None` after the last milestone.
    #[serde(default)]
    pub next_milestone: Option<Milestone>,
    #[serde(default, deserialize_with = "lenient")]
    pub inventory: Vec<Owned>,
    #[serde(default, deserialize_with = "lenient")]
    pub objectives: Vec<Objective>,
}

impl Board {
    pub fn owns(&self, cosmetic_id: &str) -> bool {
        self.inventory.iter().any(|owned| owned.id == cosmetic_id)
    }

    pub fn owned(&self, cosmetic_id: &str) -> Option<&Owned> {
        self.inventory.iter().find(|owned| owned.id == cosmetic_id)
    }

    /// The objectives of one period, in the server's order.
    pub fn in_period<'a>(&'a self, period: &'a str) -> impl Iterator<Item = &'a Objective> + 'a {
        self.objectives.iter().filter(move |objective| objective.period == period)
    }

    pub fn completed_count(&self) -> usize {
        self.objectives.iter().filter(|objective| objective.is_complete()).count()
    }

    /// The first moment any window of this board ends.
    pub fn first_end(&self) -> Option<f64> {
        first_end(&self.objectives)
    }

    /// Stars towards the next milestone, 0 to 100.
    pub fn milestone_percent(&self) -> Option<u32> {
        let next = self.next_milestone.as_ref().filter(|next| next.stars > 0)?;
        Some(((self.stars.min(next.stars) as f64 / next.stars as f64) * 100.0).floor() as u32)
    }
}

/// The periods in display order.
pub const PERIODS: [&str; 3] = ["daily", "weekly", "seasonal"];

/// "Daily" / "Weekly" / "Seasonal".
pub fn period_label(period: &str) -> String {
    match period {
        "daily" => "Daily".to_string(),
        "weekly" => "Weekly".to_string(),
        "seasonal" => "Seasonal".to_string(),
        other => crate::utils::format::field_label(other),
    }
}

/// The time left as words: "2 days 3 h", "5 h 12 min", "12 min", "less
/// than a minute", or "ended" at and after the end.
pub fn countdown_text(ends_at: f64, now: f64) -> String {
    let left = ends_at - now;
    if !left.is_finite() || left <= 0.0 {
        return "ended".to_string();
    }
    let minutes = (left / 60_000.0).floor() as u64;
    let (days, hours, mins) = (minutes / 1_440, (minutes % 1_440) / 60, minutes % 60);
    let plural = |count: u64, word: &str| format!("{} {}{}", count, word, if count == 1 { "" } else { "s" });
    match (days, hours, mins) {
        (0, 0, 0) => "less than a minute".to_string(),
        (0, 0, mins) => format!("{} min", mins),
        (0, hours, 0) => format!("{} h", hours),
        (0, hours, mins) => format!("{} h {} min", hours, mins),
        (days, 0, _) => plural(days, "day"),
        (days, hours, _) => format!("{} {} h", plural(days, "day"), hours),
    }
}

/// When a window ends, in UTC: "Thu 31 Dec 2026, 00:00 UTC".
pub fn end_text(ends_at: f64) -> Option<String> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ends_at as i64)
        .map(|moment| moment.format("%a %-d %b %Y, %H:%M UTC").to_string())
}

/// Decides when a board whose window has ended is read again: once per
/// window end. If the fresh board still shows the same ended window (this
/// device's clock runs ahead of the server's), nothing more is asked until
/// the player does, so a wrong clock cannot make a loop.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Rollover {
    reloaded_for: Option<i64>,
}

impl Rollover {
    /// True when the caller should discard the board and read it again now.
    pub fn due(&mut self, first_end: Option<f64>, now: f64) -> bool {
        let Some(end) = first_end.filter(|end| now >= *end) else {
            return false;
        };
        if self.reloaded_for == Some(end as i64) {
            return false;
        }
        self.reloaded_for = Some(end as i64);
        true
    }

    /// True when a reload was already spent on this ended window.
    pub fn stuck(&self, first_end: Option<f64>, now: f64) -> bool {
        first_end.is_some_and(|end| now >= end && self.reloaded_for == Some(end as i64))
    }
}

/// What a player wears: an id per slot, `None` for the default appearance.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Equipped {
    #[serde(default, deserialize_with = "optional_text")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "optional_text")]
    pub frame: Option<String>,
}

impl Equipped {
    /// Out of any object with an `equippedCosmetics` member (the own
    /// profile, a public profile, a directory row, the equip answer).
    /// Missing or malformed means nothing is worn.
    pub fn from_holder(holder: &Value) -> Self {
        holder.get("equippedCosmetics").cloned().and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default()
    }

    pub fn get(&self, slot: Slot) -> Option<&str> {
        match slot {
            Slot::Title => self.title.as_deref(),
            Slot::Frame => self.frame.as_deref(),
        }
    }

    /// This outfit with one slot changed and the other kept: what to send
    /// when the player edits one slot.
    pub fn with(&self, slot: Slot, id: Option<String>) -> Self {
        let mut next = self.clone();
        match slot {
            Slot::Title => next.title = id,
            Slot::Frame => next.frame = id,
        }
        next
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.frame.is_none()
    }
}

/// Why an outfit was not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EquipRefusal {
    /// 409 `COSMETIC_LOCKED`: not earned yet. Both slots are unchanged;
    /// read the board again.
    Locked,
    /// 404 `PROFILE_NOT_FOUND`: there is no public profile to wear it on.
    NoProfile,
    /// 400: an id the server does not know for that slot.
    Invalid,
    /// 401.
    SignedOut,
    /// 503 or no connection.
    Unavailable,
    Other(String),
}

impl EquipRefusal {
    pub fn text(&self) -> String {
        match self {
            EquipRefusal::Locked => "You have not earned that one yet, so nothing was changed.".to_string(),
            EquipRefusal::NoProfile => {
                "Save your public profile first (the form on this page): a title and a frame are part of it.".to_string()
            }
            EquipRefusal::Invalid => "The server does not know that title or frame, so nothing was changed.".to_string(),
            EquipRefusal::SignedOut => "You are signed out. Sign in again to change what you wear.".to_string(),
            EquipRefusal::Unavailable => "This could not be saved right now. Try again in a moment.".to_string(),
            EquipRefusal::Other(message) => message.clone(),
        }
    }
}

/// Sort an equip refusal by code, then status.
pub fn refusal_from(code: Option<&str>, status: Option<u16>, message: &str) -> EquipRefusal {
    match (code, status) {
        (Some("COSMETIC_LOCKED"), _) | (_, Some(409)) => EquipRefusal::Locked,
        (Some("PROFILE_NOT_FOUND"), _) | (_, Some(404)) => EquipRefusal::NoProfile,
        (Some("INVALID_COSMETICS"), _) | (_, Some(400)) => EquipRefusal::Invalid,
        (_, Some(401)) => EquipRefusal::SignedOut,
        (_, Some(503)) => EquipRefusal::Unavailable,
        _ => EquipRefusal::Other(message.to_string()),
    }
}

fn refusal_of(error: &PokerError) -> EquipRefusal {
    match error {
        PokerError::NetworkError(_) => EquipRefusal::Unavailable,
        PokerError::AuthenticationError(_) => EquipRefusal::SignedOut,
        other => refusal_from(api::error_code(other).as_deref(), api::error_status(other), &message_of(other)),
    }
}

// ---------------------------------------------------------------------------
// What other players wear
// ---------------------------------------------------------------------------

/// What is known about a player's outfit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Lookup {
    /// Not known yet (a read is on its way): draw the default appearance
    /// for now; `COSMETICS_EVENT` fires when it resolves.
    #[default]
    Unknown,
    /// Nothing is worn, or the player has no public profile.
    Plain,
    /// At least one slot is worn.
    Equipped(Equipped),
}

impl Lookup {
    pub fn title(&self) -> Option<&str> {
        match self {
            Lookup::Equipped(worn) => worn.title.as_deref(),
            _ => None,
        }
    }

    pub fn frame(&self) -> Option<&str> {
        match self {
            Lookup::Equipped(worn) => worn.frame.as_deref(),
            _ => None,
        }
    }

    fn of(worn: Equipped) -> Self {
        if worn.is_empty() {
            Lookup::Plain
        } else {
            Lookup::Equipped(worn)
        }
    }
}

/// The signed-in player's own profile, as far as outfits go.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outfit {
    /// What is stored as worn, whoever can see it.
    pub worn: Equipped,
    /// Whether the profile is public. A player without a saved profile has
    /// a private one.
    pub public: bool,
}

impl Outfit {
    /// Out of `GET /api/profiles/me`.
    pub fn from_profile(profile: &Value) -> Self {
        Self { worn: Equipped::from_holder(profile), public: profile.get("isPublic").and_then(Value::as_bool) == Some(true) }
    }

    /// What OTHER players see: the worn items of a public profile, nothing
    /// of a private one. This is what the player's own seat and rows show,
    /// so that nobody sees themselves differently from how others do.
    pub fn seen_by_others(&self) -> Lookup {
        if self.public {
            Lookup::of(self.worn.clone())
        } else {
            Lookup::Plain
        }
    }

    /// True when something is worn that nobody else can see.
    pub fn hidden(&self) -> bool {
        !self.public && !self.worn.is_empty()
    }
}

/// How a public-profile read ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Read {
    Worn(Equipped),
    /// 404: private, missing or deleted. Final for the session.
    NoProfile,
    /// Anything else that went wrong.
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
enum Entry {
    Loading,
    Known(Lookup),
    /// Shown as plain; may be asked for once more after `LOOKUP_RETRY_MS`.
    Failed { at: f64, retried: bool },
}

/// Outfits by player id, for one signed-in account, for one session.
#[derive(Default)]
struct Wardrobe {
    owner: Option<String>,
    entries: HashMap<String, Entry>,
    /// Read requests started, for tests and nothing else.
    started: u32,
}

impl Wardrobe {
    fn claim(&mut self, owner: Option<String>) -> bool {
        if self.owner == owner {
            return false;
        }
        self.owner = owner;
        self.entries.clear();
        true
    }

    /// What is known about `player_id` now, and whether the caller must
    /// start the one read for it.
    fn ask(&mut self, player_id: &str, now: f64) -> (Lookup, bool) {
        match self.entries.get(player_id).cloned() {
            Some(Entry::Known(lookup)) => (lookup, false),
            Some(Entry::Loading) => (Lookup::Unknown, false),
            Some(Entry::Failed { at, retried }) if retried || now - at < LOOKUP_RETRY_MS => (Lookup::Plain, false),
            Some(Entry::Failed { .. }) => {
                // The one retry: the player keeps the plain look meanwhile.
                self.entries.insert(player_id.to_string(), Entry::Failed { at: now, retried: true });
                self.started += 1;
                (Lookup::Plain, true)
            }
            None => {
                self.entries.insert(player_id.to_string(), Entry::Loading);
                self.started += 1;
                (Lookup::Unknown, true)
            }
        }
    }

    /// Take in how the read for `player_id` ended, if it was asked for
    /// under `owner`. Answers whether anything was recorded.
    fn settle(&mut self, owner: Option<&str>, player_id: &str, read: Read, now: f64) -> bool {
        if self.owner.as_deref() != owner || !self.entries.contains_key(player_id) {
            // Another account signed in meanwhile: the answer is nobody's.
            return false;
        }
        let retried = matches!(self.entries.get(player_id), Some(Entry::Failed { retried: true, .. }));
        let entry = match read {
            Read::Worn(worn) => Entry::Known(Lookup::of(worn)),
            Read::NoProfile => Entry::Known(Lookup::Plain),
            Read::Failed => Entry::Failed { at: now, retried },
        };
        self.entries.insert(player_id.to_string(), entry);
        true
    }

    /// Record an outfit learned some other way (a profile the caller read
    /// anyway, or the answer to an equip).
    fn note(&mut self, player_id: &str, worn: Equipped) -> bool {
        let entry = Entry::Known(Lookup::of(worn));
        if self.entries.get(player_id) == Some(&entry) {
            return false;
        }
        self.entries.insert(player_id.to_string(), entry);
        true
    }
}

// ---------------------------------------------------------------------------
// The kept answers
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    /// The public catalog; the same for everyone, kept until a window ends.
    catalog: Option<Catalog>,
    catalog_waiters: Vec<oneshot::Sender<Result<Catalog, String>>>,
    catalog_loading: bool,
    /// The account the private members below belong to.
    owner: Option<String>,
    latest: Option<Board>,
    read_at: f64,
    /// Raised by every `announce()`.
    wanted: u64,
    /// The value of `wanted` when the kept board was asked for.
    have: u64,
    loading: bool,
    waiters: Vec<oneshot::Sender<Result<Board, String>>>,
    wardrobe: Wardrobe,
    /// The signed-in player's own outfit: read once per session, then kept
    /// up to date by `equip` and `own_profile_changed`.
    own: Option<Outfit>,
    own_loading: bool,
    own_waiters: Vec<oneshot::Sender<Result<Outfit, String>>>,
    /// Reads of the own profile started, for tests and nothing else.
    own_started: u32,
}

impl Store {
    /// Drop everything private when the account is not `owner`. Answers
    /// whether the account changed.
    fn claim(&mut self, owner: Option<String>) -> bool {
        self.wardrobe.claim(owner.clone());
        if self.owner == owner {
            return false;
        }
        self.owner = owner;
        self.drop_private();
        true
    }

    /// Take in the own outfit (from a read, an equip or a profile save) and
    /// make the own entry of the wardrobe what others see. Answers whether
    /// that entry changed.
    fn set_own(&mut self, owner: &str, outfit: Outfit) -> bool {
        let seen = outfit.seen_by_others();
        self.own = Some(outfit);
        let entry = Entry::Known(seen);
        if self.wardrobe.entries.get(owner) == Some(&entry) {
            return false;
        }
        self.wardrobe.entries.insert(owner.to_string(), entry);
        true
    }

    fn drop_private(&mut self) {
        self.own = None;
        self.own_loading = false;
        self.own_waiters.clear();
        self.latest = None;
        self.read_at = 0.0;
        self.have = 0;
        self.wanted = self.wanted.wrapping_add(1).max(1);
        self.loading = false;
        self.waiters.clear();
    }

    /// The kept board, if it is still good at `now`: asked for after the
    /// last `announce()`, young, and with every window still open.
    fn fresh(&self, now: f64) -> Option<Board> {
        self.latest
            .clone()
            .filter(|board| self.have == self.wanted && now - self.read_at < FRESH_MS && !board.first_end().is_some_and(|end| now >= end))
    }

    /// The kept catalog, unless one of its windows has ended.
    fn current_catalog(&self, now: f64) -> Option<Catalog> {
        self.catalog.clone().filter(|catalog| !catalog.first_end().is_some_and(|end| now >= end))
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

fn store<T>(work: impl FnOnce(&mut Store) -> T) -> T {
    STORE.with(|store| work(&mut store.borrow_mut()))
}

fn account() -> Option<String> {
    use crate::services::auth_service;
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

fn signed_out() -> PokerError {
    PokerError::AuthenticationError("Please sign in again".to_string())
}

fn message_of(error: &PokerError) -> String {
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(error) => error.to_string(),
    }
}

/// Follow the session and the progression event, once. A settled hand or
/// tournament and a progression notice already fire `primo-progress`; the
/// board changes at the same moments, so it is marked out of date with it.
fn watch() {
    if WATCHING.with(|watching| watching.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    gloo_events::EventListener::new(&window, api::SESSION_EVENT, |_| {
        if store(|store| store.claim(account())) {
            api::notify(CHALLENGES_EVENT);
            api::notify(COSMETICS_EVENT);
        }
    })
    .forget();
    gloo_events::EventListener::new(&window, crate::services::progression_service::PROGRESS_EVENT, |_| announce()).forget();
}

/// Say that the signed-in player's board may have changed. The kept board
/// is marked out of date, then `CHALLENGES_EVENT` fires.
pub fn announce() {
    store(|store| store.wanted = store.wanted.wrapping_add(1));
    api::notify(CHALLENGES_EVENT);
}

/// As `announce`, unless the board was read (or is being read) within the
/// last `ms` milliseconds: for "something may have been missed" signals
/// such as the notification socket connecting, which also fires when a
/// page has only just opened and read everything.
pub fn announce_if_older(ms: f64) {
    let now = js_sys::Date::now();
    if store(|store| store.loading || (store.latest.is_some() && now - store.read_at < ms)) {
        return;
    }
    announce();
}

/// Drop the board, the inventory and every remembered outfit. The service
/// also does this by itself on sign-out and when another account signs in.
pub fn forget() {
    store(|store| {
        store.owner = None;
        store.drop_private();
        store.wardrobe.owner = None;
        store.wardrobe.entries.clear();
    });
}

/// Drop the kept catalog and board because a window ended; the next
/// `catalog()` and `board()` ask the server.
pub fn rollover() {
    store(|store| {
        store.catalog = None;
        store.latest = None;
        store.read_at = 0.0;
    });
}

/// The kept board of the signed-in player, without a request.
pub fn latest() -> Option<Board> {
    let owner = account()?;
    store(|store| store.latest.clone().filter(|_| store.owner.as_deref() == Some(owner.as_str())))
}

/// The kept catalog, without a request.
pub fn known_catalog() -> Option<Catalog> {
    store(|store| store.catalog.clone())
}

/// A cosmetic by id from the kept catalog, without a request. `None` when
/// the catalog has not been read yet or does not have the id: show the
/// default appearance. `ensure_catalog()` starts the read;
/// `COSMETICS_EVENT` fires when it is there.
pub fn cosmetic(id: &str) -> Option<Cosmetic> {
    store(|store| store.catalog.as_ref().and_then(|catalog| catalog.cosmetic(id)).cloned())
}

/// The name of an objective from the kept catalog.
pub fn objective_name(id: &str) -> Option<String> {
    store(|store| store.catalog.as_ref().and_then(|catalog| catalog.objective(id)).map(|objective| objective.name.clone()))
}

/// The label of a cosmetic ("Ember frame") from the kept catalog.
pub fn cosmetic_label(id: &str) -> Option<String> {
    cosmetic(id).map(|cosmetic| cosmetic.label())
}

/// Start reading the catalog if it is not known and not on its way. Never
/// waits; `COSMETICS_EVENT` fires when it arrives.
pub fn ensure_catalog() {
    let needed = store(|store| store.catalog.is_none() && !store.catalog_loading);
    if needed {
        wasm_bindgen_futures::spawn_local(async {
            let _ = catalog().await;
        });
    }
}

/// The public catalog. Read once per session and kept until one of its
/// windows ends; concurrent callers share one request.
pub async fn catalog() -> Result<Catalog, PokerError> {
    enum Step {
        Known(Catalog),
        Wait(oneshot::Receiver<Result<Catalog, String>>),
        Load,
    }
    watch();
    let now = js_sys::Date::now();
    let step = store(|store| {
        if let Some(catalog) = store.current_catalog(now) {
            return Step::Known(catalog);
        }
        if store.catalog_loading {
            let (sender, receiver) = oneshot::channel();
            store.catalog_waiters.push(sender);
            return Step::Wait(receiver);
        }
        store.catalog_loading = true;
        Step::Load
    });
    match step {
        Step::Known(catalog) => Ok(catalog),
        Step::Wait(receiver) => match receiver.await {
            Ok(answer) => answer.map_err(PokerError::GameError),
            Err(_) => Err(PokerError::NetworkError("The request was abandoned".to_string())),
        },
        Step::Load => {
            let answer = api::get::<Catalog>("/api/challenges", Auth::None).await;
            let waiters = store(|store| {
                store.catalog_loading = false;
                if let Ok(catalog) = &answer {
                    store.catalog = Some(catalog.clone());
                }
                std::mem::take(&mut store.catalog_waiters)
            });
            let shared = answer.as_ref().map(Clone::clone).map_err(message_of);
            for waiter in waiters {
                let _ = waiter.send(shared.clone());
            }
            if answer.is_ok() {
                api::notify(COSMETICS_EVENT);
            }
            answer
        }
    }
}

/// The signed-in player's board. Shared: concurrent callers get one
/// request, and an answer younger than `FRESH_MS` is reused unless
/// `announce()` came after it.
pub async fn board() -> Result<Board, PokerError> {
    enum Step {
        Known(Board),
        Wait(oneshot::Receiver<Result<Board, String>>),
        Load(u64),
    }
    watch();
    let Some(owner) = account() else {
        forget();
        return Err(signed_out());
    };
    let now = js_sys::Date::now();
    let step = store(|store| {
        store.claim(Some(owner.clone()));
        if let Some(known) = store.fresh(now) {
            return Step::Known(known);
        }
        if store.loading {
            let (sender, receiver) = oneshot::channel();
            store.waiters.push(sender);
            return Step::Wait(receiver);
        }
        store.loading = true;
        Step::Load(store.wanted)
    });
    match step {
        Step::Known(known) => Ok(known),
        Step::Wait(receiver) => match receiver.await {
            Ok(answer) => answer.map_err(PokerError::GameError),
            Err(_) => Err(signed_out()),
        },
        Step::Load(wanted) => {
            let answer = api::get::<Board>("/api/players/me/challenges", Auth::Bearer).await;
            // The account may have changed while the request was out: the
            // answer belongs to nobody then.
            if account().as_deref() != Some(owner.as_str()) {
                forget();
                return Err(signed_out());
            }
            let waiters = store(|store| {
                if store.owner.as_deref() != Some(owner.as_str()) {
                    return Vec::new();
                }
                store.loading = false;
                if let Ok(board) = &answer {
                    store.latest = Some(board.clone());
                    store.read_at = js_sys::Date::now();
                    store.have = wanted;
                }
                std::mem::take(&mut store.waiters)
            });
            let shared = answer.as_ref().map(Clone::clone).map_err(message_of);
            for waiter in waiters {
                let _ = waiter.send(shared.clone());
            }
            answer
        }
    }
}

/// The signed-in player's own outfit and whether others can see it. Read
/// from `GET /api/profiles/me` ONCE per session and shared by everything
/// that needs it (the profile's collection, the own seat, own rows); after
/// that it follows `equip` and `own_profile_changed` without a request.
pub async fn my_outfit() -> Result<Outfit, PokerError> {
    enum Step {
        Known(Outfit),
        Wait(oneshot::Receiver<Result<Outfit, String>>),
        Load,
    }
    watch();
    let Some(owner) = account() else {
        forget();
        return Err(signed_out());
    };
    let step = store(|store| {
        store.claim(Some(owner.clone()));
        if let Some(own) = store.own.clone() {
            return Step::Known(own);
        }
        if store.own_loading {
            let (sender, receiver) = oneshot::channel();
            store.own_waiters.push(sender);
            return Step::Wait(receiver);
        }
        store.own_loading = true;
        store.own_started += 1;
        Step::Load
    });
    match step {
        Step::Known(own) => Ok(own),
        Step::Wait(receiver) => match receiver.await {
            Ok(answer) => answer.map_err(PokerError::GameError),
            Err(_) => Err(signed_out()),
        },
        Step::Load => {
            let answer = api::get::<Value>("/api/profiles/me", Auth::Bearer).await.map(|profile| Outfit::from_profile(&profile));
            if account().as_deref() != Some(owner.as_str()) {
                forget();
                return Err(signed_out());
            }
            own_read_ends(&owner, true, answer.as_ref().map(Clone::clone).map_err(message_of));
            answer
        }
    }
}

/// Another part of the client (the account service) is about to read
/// `GET /api/profiles/me`: let everyone who wants the own outfit wait for
/// that answer instead of asking again. Answers a ticket to hand to
/// `own_profile_read` together with the outcome.
pub fn own_profile_read_begins() -> Option<(String, bool)> {
    watch();
    let owner = account()?;
    let leads = store(|store| {
        store.claim(Some(owner.clone()));
        if store.own_loading {
            return false;
        }
        store.own_loading = true;
        store.own_started += 1;
        true
    });
    Some((owner, leads))
}

/// The outcome of the read announced with `own_profile_read_begins`: the
/// profile as the server sent it, or nothing when the read failed.
pub fn own_profile_read(ticket: Option<(String, bool)>, profile: Option<&Value>) {
    let Some((owner, leads)) = ticket else { return };
    if account().as_deref() != Some(owner.as_str()) {
        return;
    }
    let outcome = profile.map(Outfit::from_profile).ok_or_else(|| "Your profile could not be read.".to_string());
    if leads || outcome.is_ok() {
        own_read_ends(&owner, leads, outcome);
    }
}

/// Take in a finished read of the own profile. `leads` is true for the
/// read that everyone else is waiting for.
fn own_read_ends(owner: &str, leads: bool, outcome: Result<Outfit, String>) {
    let (waiters, changed) = store(|store| {
        if store.owner.as_deref() != Some(owner) {
            return (Vec::new(), false);
        }
        let changed = match &outcome {
            Ok(outfit) => store.set_own(owner, outfit.clone()),
            Err(_) => false,
        };
        if !leads {
            return (Vec::new(), changed);
        }
        store.own_loading = false;
        (std::mem::take(&mut store.own_waiters), changed)
    });
    for waiter in waiters {
        let _ = waiter.send(outcome.clone());
    }
    if changed {
        api::notify(COSMETICS_EVENT);
    }
}

/// What the signed-in player has stored as worn (see `my_outfit`).
pub async fn my_equipped() -> Result<Equipped, PokerError> {
    my_outfit().await.map(|outfit| outfit.worn)
}

/// Tell the service that the signed-in player's profile was saved or
/// removed. With the new visibility (`Some(is_public)`) and a known outfit
/// nothing is requested; otherwise the kept outfit is dropped and read
/// again when next needed. Fires `COSMETICS_EVENT` when what others see
/// changed.
pub fn own_profile_changed(is_public: Option<bool>) {
    let Some(owner) = account() else { return };
    let changed = store(|store| {
        store.claim(Some(owner.clone()));
        match (is_public, store.own.clone()) {
            (Some(public), Some(own)) => store.set_own(&owner, Outfit { public, ..own }),
            _ => {
                store.own = None;
                store.wardrobe.entries.remove(&owner).is_some()
            }
        }
    });
    if changed {
        api::notify(COSMETICS_EVENT);
    }
}

/// Replace BOTH slots. To change one, pass the other's current value
/// (`Equipped::with` builds that). `None` clears a slot. Answers what the
/// server now stores, updates the kept own outfit and fires
/// `COSMETICS_EVENT` when what others see changed. After
/// `EquipRefusal::Locked` nothing changed on the server and the board has
/// been marked out of date.
pub async fn equip(title: Option<String>, frame: Option<String>) -> Result<Equipped, EquipRefusal> {
    watch();
    let Some(owner) = account() else {
        return Err(EquipRefusal::SignedOut);
    };
    let body = Equipped { title, frame };
    match api::put::<Equipped, Value>("/api/profiles/me/cosmetics", &body, Auth::Bearer).await {
        Ok(answer) => {
            let worn = Equipped::from_holder(&answer);
            if account().as_deref() == Some(owner.as_str()) {
                let changed = store(|store| {
                    store.claim(Some(owner.clone()));
                    match store.own.clone() {
                        // Visibility is known: seats and rows follow at once.
                        Some(own) => store.set_own(&owner, Outfit { worn: worn.clone(), ..own }),
                        // Not known: forget the entry; it is read when next asked for.
                        None => store.wardrobe.entries.remove(&owner).is_some(),
                    }
                });
                if changed {
                    api::notify(COSMETICS_EVENT);
                }
            }
            Ok(worn)
        }
        Err(error) => {
            let refusal = refusal_of(&error);
            if refusal == EquipRefusal::Locked {
                // What the page believed was owned is wrong: read it again.
                announce();
            }
            Err(refusal)
        }
    }
}

/// What a player wears, from memory, at once. The first time a player id
/// is asked about in a session this starts ONE read of that player's
/// public profile and answers `Lookup::Unknown`; `COSMETICS_EVENT` fires when it
/// resolves. A private, missing or deleted profile is remembered as
/// `Plain` for the session; any other failure shows `Plain` and may be
/// asked for once more after `LOOKUP_RETRY_MS`. Everything is dropped on
/// sign-out and when another account signs in. Signed out, it answers
/// `Plain` and reads nothing.
///
/// The signed-in player's own id answers what OTHERS see: the worn items
/// when the own profile is public, `Plain` while it is private or not
/// saved. It comes from the one shared read of `/api/profiles/me`
/// (`my_outfit`) and follows `equip` and `own_profile_changed`.
pub fn equipped_of(player_id: &str) -> Lookup {
    let player_id = player_id.trim();
    if player_id.is_empty() {
        return Lookup::Plain;
    }
    watch();
    let Some(owner) = account() else {
        return Lookup::Plain;
    };
    let (lookup, start) = store(|store| {
        store.claim(Some(owner.clone()));
        if player_id == owner {
            if let Some(own) = &store.own {
                // Known already (the profile page read it): no request.
                return (own.seen_by_others(), false);
            }
        }
        store.wardrobe.ask(player_id, js_sys::Date::now())
    });
    if start {
        ensure_catalog();
        let player_id = player_id.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            if player_id == owner {
                // The own profile is read once for everything; a success
                // records the own entry itself (what OTHERS see).
                if my_outfit().await.is_err() && store(|store| store.wardrobe.settle(account().as_deref().filter(|now| *now == owner), &player_id, Read::Failed, js_sys::Date::now())) {
                    api::notify(COSMETICS_EVENT);
                }
                return;
            }
            let read = match api::get::<Value>(&format!("/api/profiles/{}", player_id), Auth::Bearer).await {
                Ok(profile) => Read::Worn(Equipped::from_holder(&profile)),
                Err(error) if api::error_status(&error) == Some(404) => Read::NoProfile,
                Err(_) => Read::Failed,
            };
            let now = account();
            if store(|store| store.wardrobe.settle(now.as_deref().filter(|now| *now == owner), &player_id, read, js_sys::Date::now())) {
                api::notify(COSMETICS_EVENT);
            }
        });
    }
    lookup
}

/// Record what a player wears from a profile the caller has read anyway
/// (any object with `equippedCosmetics`), so that `equipped_of` needs no
/// request for them. Fires `COSMETICS_EVENT` when it changed anything.
pub fn note_profile(player_id: &str, profile: &Value) {
    note_equipped(player_id, Equipped::from_holder(profile));
}

/// As `note_profile`, with the outfit already read.
pub fn note_equipped(player_id: &str, worn: Equipped) {
    let Some(owner) = account() else { return };
    let changed = store(|store| {
        store.claim(Some(owner.clone()));
        if player_id.trim() == owner {
            // The own PUBLIC profile was read by someone: it is public.
            return store.set_own(&owner, Outfit { worn, public: true });
        }
        store.wardrobe.note(player_id.trim(), worn)
    });
    if changed {
        api::notify(COSMETICS_EVENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DAY: f64 = 86_400_000.0;
    const START: f64 = 1_798_588_800_000.0; // 30 Dec 2026 00:00 UTC

    fn catalog() -> Catalog {
        // As recorded from staging, shortened.
        serde_json::from_value(json!({
            "version": 1,
            "objectives": [
                {"id": "daily-deal", "period": "daily", "name": "First deal", "description": "Finish a cash hand", "metric": "cashHands", "target": 1, "rewardId": "regular", "startsAt": START, "endsAt": START + DAY},
                {"id": "weekly-hands", "period": "weekly", "name": "Ten hands", "description": "Finish ten cash hands", "metric": "cashHands", "target": 10, "rewardId": "tidal", "startsAt": 1798416000000u64, "endsAt": 1799020800000u64},
                {"id": "season-payout", "period": "seasonal", "name": "In the prizes", "description": "Place in the money in a tournament", "metric": "tournamentsPaid", "target": 1, "rewardId": "crown", "startsAt": 1790812800000u64, "endsAt": 1798761600000u64}
            ],
            "cosmetics": [
                {"id": "regular", "slot": "title", "name": "Table Regular"},
                {"id": "ember", "slot": "frame", "name": "Ember", "colors": ["#FC9842", "#DE3444"]},
                {"id": "tidal", "slot": "frame", "name": "Tidal", "colors": ["#4ADEFF", "#225BCE"]},
                {"id": "crown", "slot": "frame", "name": "Crown", "colors": ["#FFE381", "#B87210"]},
                {"id": "stargazer", "slot": "title", "name": "Stargazer"}
            ],
            "milestones": [{"stars": 10, "rewardId": "stargazer"}, {"stars": 30, "rewardId": "eclipse"}, {"stars": 100, "rewardId": "constellation"}]
        }))
        .unwrap()
    }

    fn board() -> Board {
        serde_json::from_value(json!({
            "version": 1, "stars": 2, "nextMilestone": {"stars": 10, "rewardId": "stargazer"},
            "inventory": [{"id": "regular", "unlockedAt": 1798598445559u64}, {"id": "ember", "unlockedAt": 1798598449346u64}],
            "objectives": [
                {"id": "daily-deal", "period": "daily", "name": "First deal", "description": "Finish a cash hand", "metric": "cashHands", "target": 1, "rewardId": "regular", "startsAt": START, "endsAt": START + DAY, "current": 2, "remaining": 0, "completedAt": 1798598445559u64},
                {"id": "weekly-hands", "period": "weekly", "name": "Ten hands", "description": "Finish ten cash hands", "metric": "cashHands", "target": 10, "rewardId": "tidal", "startsAt": 1798416000000u64, "endsAt": 1799020800000u64, "current": 2, "remaining": 8, "completedAt": null}
            ]
        }))
        .unwrap()
    }

    fn worn(title: Option<&str>, frame: Option<&str>) -> Equipped {
        Equipped { title: title.map(str::to_string), frame: frame.map(str::to_string) }
    }

    #[test]
    fn the_catalog_as_recorded_from_staging() {
        let catalog = catalog();
        assert_eq!(catalog.objectives.len(), 3);
        assert_eq!(catalog.objectives[0].reward_id.as_deref(), Some("regular"));
        assert_eq!(catalog.objectives[0].starts_at, Some(START));
        assert!(!catalog.objectives[0].is_complete());
        assert_eq!(catalog.cosmetic("ember").unwrap().slot, Slot::Frame);
        assert_eq!(catalog.cosmetic("ember").unwrap().colors, Some(("#FC9842".to_string(), "#DE3444".to_string())));
        assert_eq!(catalog.cosmetic("regular").unwrap().colors, None);
        assert_eq!(catalog.cosmetic("regular").unwrap().label(), "Table Regular title");
        assert_eq!(catalog.cosmetic("ember").unwrap().label(), "Ember frame");
        assert_eq!(catalog.milestones[2], Milestone { stars: 100, reward_id: "constellation".to_string() });
        assert_eq!(catalog.source_of("tidal").as_deref(), Some("Weekly challenge \"Ten hands\""));
        assert_eq!(catalog.source_of("stargazer").as_deref(), Some("10 stars"));
        assert_eq!(catalog.source_of("nothing"), None);
        assert_eq!(catalog.first_end(), Some(START + DAY), "the daily window ends first");
    }

    #[test]
    fn the_board_as_recorded_from_staging() {
        let board = board();
        assert_eq!(board.stars, 2);
        assert_eq!(board.next_milestone.as_ref().map(|next| next.stars), Some(10));
        assert_eq!(board.milestone_percent(), Some(20));
        assert!(board.owns("ember") && !board.owns("tidal"));
        assert_eq!(board.owned("regular").and_then(|owned| owned.unlocked_at), Some(1798598445559.0));
        assert_eq!(board.completed_count(), 1);
        assert_eq!(board.in_period("weekly").count(), 1);
        let done = &board.objectives[0];
        assert!(done.is_complete());
        assert_eq!(done.remaining, 0);
        // After the last milestone the server sends null.
        let last: Board = serde_json::from_value(json!({"stars": 120, "nextMilestone": null, "inventory": [], "objectives": []})).unwrap();
        assert_eq!(last.next_milestone, None);
        assert_eq!(last.milestone_percent(), None);
    }

    #[test]
    fn an_occurrence_is_the_objective_and_the_start_of_its_window() {
        let board = board();
        assert_eq!(board.objectives[0].key(), ("daily-deal".to_string(), START as i64));
        // The same objective tomorrow is another occurrence.
        let mut tomorrow = board.objectives[0].clone();
        tomorrow.starts_at = Some(START + DAY);
        assert_ne!(tomorrow.key(), board.objectives[0].key());
        // A notification names the occurrence the same way.
        assert_eq!(occurrence_key("daily-deal", START), board.objectives[0].key());
    }

    #[test]
    fn the_bar_is_clamped_and_the_count_is_raw() {
        // The count carries on past the target; only the bar stops.
        let over = Objective { target: 100, current: 105, completed_at: Some(1.0), ..Objective::default() };
        assert_eq!(over.percent(), 100);
        assert_eq!(over.shown(), 105);
        assert_eq!(over.count_text(), "105 of 100");
        // Counts above the target without a completion time still stop the bar at 100.
        let odd = Objective { target: 2, current: 7, ..Objective::default() };
        assert_eq!((odd.percent(), odd.shown()), (100, 7));
        // Completed with a count that lags behind: never less than the target.
        let lagging = Objective { target: 3, current: 2, completed_at: Some(1.0), ..Objective::default() };
        assert_eq!((lagging.percent(), lagging.count_text()), (100, "3 of 3".to_string()));
        let part = Objective { target: 10, current: 2, ..Objective::default() };
        assert_eq!((part.percent(), part.count_text()), (20, "2 of 10".to_string()));
        let third = Objective { target: 3, current: 2, ..Objective::default() };
        assert_eq!(third.percent(), 66, "never rounded up to look further along");
        assert_eq!(Objective::default().percent(), 0, "no target: nothing to divide by");
        let big = Objective { target: 100, current: 99, ..Objective::default() };
        assert_eq!(big.percent(), 99);
    }

    #[test]
    fn countdowns_are_words() {
        let end = START + DAY;
        assert_eq!(countdown_text(end, end - 30_000.0), "less than a minute");
        assert_eq!(countdown_text(end, end - 60_000.0), "1 min");
        assert_eq!(countdown_text(end, end - 12.5 * 60_000.0), "12 min");
        assert_eq!(countdown_text(end, end - 3_600_000.0), "1 h");
        assert_eq!(countdown_text(end, end - (5.0 * 60.0 + 12.0) * 60_000.0), "5 h 12 min");
        assert_eq!(countdown_text(end, end - DAY), "1 day");
        assert_eq!(countdown_text(end, end - (2.0 * DAY + 3.5 * 3_600_000.0)), "2 days 3 h");
        assert_eq!(countdown_text(end, end), "ended", "the end is exclusive");
        assert_eq!(countdown_text(end, end + 5.0), "ended");
        assert_eq!(countdown_text(f64::NAN, end), "ended");
        assert_eq!(end_text(end).as_deref(), Some("Thu 31 Dec 2026, 00:00 UTC"));
        assert_eq!(end_text(1798761600000.0).as_deref(), Some("Fri 1 Jan 2027, 00:00 UTC"));
    }

    #[test]
    fn a_window_that_ended_is_reloaded_once_and_never_in_a_loop() {
        let end = Some(START + DAY);
        let mut rollover = Rollover::default();
        assert!(!rollover.due(end, START + DAY - 1.0), "still open");
        assert!(!rollover.stuck(end, START + DAY - 1.0));
        assert!(rollover.due(end, START + DAY), "ended: discard and read again");
        // The fresh board still shows the same window (a fast local clock):
        assert!(!rollover.due(end, START + DAY + 1_000.0), "not again");
        assert!(!rollover.due(end, START + DAY + 60_000.0));
        assert!(rollover.stuck(end, START + DAY + 1_000.0));
        // The fresh board shows the next window: all is well, and its end is
        // handled in its turn.
        let next = Some(START + 2.0 * DAY);
        assert!(!rollover.due(next, START + DAY + 1_000.0));
        assert!(!rollover.stuck(next, START + DAY + 1_000.0));
        assert!(rollover.due(next, START + 2.0 * DAY));
        assert!(!rollover.due(None, START), "no dates, nothing to do");
    }

    #[test]
    fn a_kept_board_or_catalog_is_not_used_past_its_window() {
        let mut store = Store { latest: Some(board()), read_at: START + DAY - 1_000.0, wanted: 3, have: 3, catalog: Some(catalog()), ..Store::default() };
        assert!(store.fresh(START + DAY - 500.0).is_some());
        assert!(store.fresh(START + DAY).is_none(), "the daily window ended");
        assert!(store.current_catalog(START + DAY - 1.0).is_some());
        assert!(store.current_catalog(START + DAY).is_none());
        // Out of date after an announcement, and too old after a while.
        store.wanted = 4;
        assert!(store.fresh(START + DAY - 500.0).is_none());
        store.have = 4;
        assert!(store.fresh(START + DAY - 900.0 + FRESH_MS).is_none());
    }

    #[test]
    fn the_board_belongs_to_one_account() {
        let mut store = Store { owner: Some("me".to_string()), latest: Some(board()), read_at: 5.0, wanted: 2, have: 2, catalog: Some(catalog()), ..Store::default() };
        assert!(!store.claim(Some("me".to_string())));
        assert!(store.latest.is_some(), "the same account keeps it");
        assert!(store.claim(Some("someone else".to_string())));
        assert!(store.latest.is_none() && store.read_at == 0.0);
        assert_ne!(store.have, store.wanted, "and whatever arrives late is out of date");
        assert!(store.catalog.is_some(), "the public catalog stays");
        store.latest = Some(board());
        assert!(store.claim(None));
        assert!(store.latest.is_none(), "signed out");
    }

    #[test]
    fn changing_one_slot_keeps_the_other() {
        let both = worn(Some("regular"), Some("ember"));
        assert_eq!(both.with(Slot::Frame, Some("tidal".to_string())), worn(Some("regular"), Some("tidal")));
        assert_eq!(both.with(Slot::Title, None), worn(None, Some("ember")));
        assert_eq!(both.with(Slot::Frame, None).with(Slot::Title, None), Equipped::default());
        assert!(Equipped::default().is_empty());
        // Both slots are always sent, null included.
        assert_eq!(serde_json::to_value(both.with(Slot::Title, None)).unwrap(), json!({"title": null, "frame": "ember"}));
        assert_eq!(serde_json::to_value(Equipped::default()).unwrap(), json!({"title": null, "frame": null}));
        assert_eq!(both.get(Slot::Frame), Some("ember"));
    }

    #[test]
    fn what_is_worn_is_read_from_any_holder() {
        let profile = json!({"playerId": "p", "displayName": "pt", "equippedCosmetics": {"title": "regular", "frame": null}});
        assert_eq!(Equipped::from_holder(&profile), worn(Some("regular"), None));
        assert_eq!(Equipped::from_holder(&json!({"equippedCosmetics": {"title": "regular", "frame": "ember"}})).frame.as_deref(), Some("ember"));
        // Older servers, private profiles and odd values: nothing is worn.
        for holder in [json!({}), json!({"equippedCosmetics": null}), json!({"equippedCosmetics": "ember"}), json!({"equippedCosmetics": {"title": 5, "frame": ""}})] {
            assert_eq!(Equipped::from_holder(&holder), Equipped::default(), "{}", holder);
        }
    }

    #[test]
    fn unknown_ids_fall_back_to_the_default_appearance() {
        let catalog = catalog();
        assert!(catalog.cosmetic("from-a-newer-catalog").is_none());
        // A known id in the wrong slot is not worn there.
        assert!(catalog.cosmetic_in(Slot::Title, "ember").is_none());
        assert!(catalog.cosmetic_in(Slot::Frame, "ember").is_some());
        // A cosmetic of a kind this client does not know is skipped; the
        // rest of the catalog still reads.
        let newer: Catalog = serde_json::from_value(json!({
            "version": 2,
            "cosmetics": [{"id": "sparkle", "slot": "trail", "name": "Sparkle"}, {"id": "regular", "slot": "title", "name": "Table Regular"}, {"slot": "title"}],
            "objectives": [{"id": "x", "period": "monthly", "target": 3, "somethingNew": true}],
            "milestones": []
        }))
        .unwrap();
        assert_eq!(newer.cosmetics.len(), 1);
        assert_eq!(period_label("monthly"), "Monthly");
        assert_eq!(newer.objectives[0].reward_id, None);
        assert!(newer.cosmetic("whatever").is_none());
    }

    #[test]
    fn only_strict_hex_colours_reach_a_style() {
        for good in ["#FC9842", "#de3444", "#000000", "#AbCdEf"] {
            assert!(is_hex_colour(good), "{}", good);
        }
        for bad in ["FC9842", "#FC984", "#FC98422", "#FC984G", "#fff", "red", "", "#FC9842;background:url(x)", " #FC9842", "#FC9842 ", "rgb(1,2,3)", "#ＦＣ９", "var(--x)"] {
            assert!(!is_hex_colour(bad), "{}", bad);
        }
        let frame = |colors: Value| serde_json::from_value::<Cosmetic>(json!({"id": "f", "slot": "frame", "name": "F", "colors": colors})).unwrap();
        assert_eq!(frame(json!(["#FC9842", "#DE3444"])).frame_style().as_deref(), Some("--cz-a:#FC9842;--cz-b:#DE3444"), "in the server's order");
        for colors in [
            json!(["#FC9842", "red"]),
            json!(["#FC9842"]),
            json!(["#FC9842", "#DE3444", "#000000"]),
            json!(["#FC9842;x:url(//evil)", "#DE3444"]),
            json!("#FC9842"),
            json!(null),
            json!([1, 2]),
        ] {
            let cosmetic = frame(colors.clone());
            assert_eq!(cosmetic.colors, None, "{}", colors);
            assert_eq!(cosmetic.frame_style(), None, "no frame rather than a wrong one: {}", colors);
        }
        // A title never has a frame style, whatever it carries.
        let title: Cosmetic = serde_json::from_value(json!({"id": "t", "slot": "title", "name": "T", "colors": ["#FC9842", "#DE3444"]})).unwrap();
        assert_eq!(title.frame_style(), None);
        // Even a hand-built value is checked at the last step.
        let forged = Cosmetic { id: "x".into(), slot: Slot::Frame, name: "X".into(), colors: Some(("red".into(), "#000000".into())) };
        assert_eq!(forged.frame_style(), None);
    }

    #[test]
    fn equip_refusals_are_sorted() {
        assert_eq!(refusal_from(Some("COSMETIC_LOCKED"), Some(409), "Earn this cosmetic before equipping it"), EquipRefusal::Locked);
        assert_eq!(refusal_from(Some("PROFILE_NOT_FOUND"), Some(404), "Create a profile first"), EquipRefusal::NoProfile);
        assert_eq!(refusal_from(Some("INVALID_COSMETICS"), Some(400), "Unknown cosmetic for this slot"), EquipRefusal::Invalid);
        assert_eq!(refusal_from(None, Some(401), "x"), EquipRefusal::SignedOut);
        assert_eq!(refusal_from(None, Some(503), "x"), EquipRefusal::Unavailable);
        assert_eq!(refusal_from(None, None, "odd"), EquipRefusal::Other("odd".to_string()));
        assert!(EquipRefusal::Locked.text().contains("nothing was changed"));
    }

    #[test]
    fn one_profile_read_per_player_per_session() {
        let mut wardrobe = Wardrobe::default();
        wardrobe.claim(Some("me".to_string()));
        assert_eq!(wardrobe.ask("p1", 0.0), (Lookup::Unknown, true), "the first question starts the read");
        // Every seat and row asking while it is out gets "unknown" and starts nothing.
        for _ in 0..50 {
            assert_eq!(wardrobe.ask("p1", 10.0), (Lookup::Unknown, false));
        }
        assert!(wardrobe.settle(Some("me"), "p1", Read::Worn(worn(Some("regular"), Some("ember"))), 20.0));
        // Hand after hand, the answer comes from memory.
        for hand in 0..50 {
            let (lookup, start) = wardrobe.ask("p1", 1_000_000.0 * hand as f64);
            assert!(!start);
            assert_eq!((lookup.title(), lookup.frame()), (Some("regular"), Some("ember")));
        }
        assert_eq!(wardrobe.started, 1);
        // Another player is another read; a public profile wearing nothing is plain.
        assert_eq!(wardrobe.ask("p2", 0.0), (Lookup::Unknown, true));
        wardrobe.settle(Some("me"), "p2", Read::Worn(Equipped::default()), 5.0);
        assert_eq!(wardrobe.ask("p2", 6.0), (Lookup::Plain, false));
        assert_eq!(wardrobe.started, 2);
    }

    #[test]
    fn no_public_profile_is_remembered_and_other_failures_get_one_retry() {
        let mut wardrobe = Wardrobe::default();
        wardrobe.claim(Some("me".to_string()));
        // 404: private, missing or deleted. Final.
        wardrobe.ask("private", 0.0);
        wardrobe.settle(Some("me"), "private", Read::NoProfile, 1.0);
        for later in [2.0, LOOKUP_RETRY_MS * 10.0, LOOKUP_RETRY_MS * 1000.0] {
            assert_eq!(wardrobe.ask("private", later), (Lookup::Plain, false), "never asked again");
        }
        // Another failure: plain for now, one more try later, then final.
        wardrobe.ask("flaky", 0.0);
        wardrobe.settle(Some("me"), "flaky", Read::Failed, 100.0);
        assert_eq!(wardrobe.ask("flaky", 100.0 + LOOKUP_RETRY_MS - 1.0), (Lookup::Plain, false), "not yet");
        assert_eq!(wardrobe.ask("flaky", 100.0 + LOOKUP_RETRY_MS), (Lookup::Plain, true), "the one retry");
        assert_eq!(wardrobe.ask("flaky", 100.0 + LOOKUP_RETRY_MS + 5.0), (Lookup::Plain, false), "while it is out");
        wardrobe.settle(Some("me"), "flaky", Read::Failed, 200_000.0);
        assert_eq!(wardrobe.ask("flaky", 200_000.0 + LOOKUP_RETRY_MS * 5.0), (Lookup::Plain, false), "no third request");
        assert_eq!(wardrobe.started, 3);
        // A retry that works is kept.
        wardrobe.ask("slow", 0.0);
        wardrobe.settle(Some("me"), "slow", Read::Failed, 0.0);
        assert!(wardrobe.ask("slow", LOOKUP_RETRY_MS).1);
        wardrobe.settle(Some("me"), "slow", Read::Worn(worn(None, Some("tidal"))), LOOKUP_RETRY_MS + 1.0);
        assert_eq!(wardrobe.ask("slow", LOOKUP_RETRY_MS + 2.0).0.frame(), Some("tidal"));
    }

    #[test]
    fn outfits_are_dropped_when_the_account_changes() {
        let mut wardrobe = Wardrobe::default();
        wardrobe.claim(Some("me".to_string()));
        wardrobe.ask("p1", 0.0);
        wardrobe.settle(Some("me"), "p1", Read::Worn(worn(Some("regular"), None)), 1.0);
        wardrobe.ask("p2", 0.0);
        assert!(!wardrobe.claim(Some("me".to_string())), "the same account keeps them");
        assert_eq!(wardrobe.entries.len(), 2);
        // Sign-out.
        assert!(wardrobe.claim(None));
        assert!(wardrobe.entries.is_empty());
        // Another account: the answer still on its way for the first is dropped.
        wardrobe.claim(Some("other".to_string()));
        assert!(!wardrobe.settle(Some("me"), "p2", Read::Worn(worn(None, Some("ember"))), 2.0));
        assert!(!wardrobe.settle(None, "p2", Read::Worn(worn(None, Some("ember"))), 2.0));
        assert!(wardrobe.entries.is_empty());
        // And the new account asks for itself.
        assert_eq!(wardrobe.ask("p1", 3.0), (Lookup::Unknown, true));
        // Through the store, the board goes with them.
        let mut store = Store { owner: Some("me".to_string()), latest: Some(board()), ..Store::default() };
        store.wardrobe.claim(Some("me".to_string()));
        store.wardrobe.note("p9", worn(Some("regular"), None));
        store.claim(Some("other".to_string()));
        assert!(store.latest.is_none() && store.wardrobe.entries.is_empty());
    }

    #[test]
    fn the_own_seat_shows_what_others_see() {
        // As `GET /api/profiles/me` answers for a saved public profile.
        let public = Outfit::from_profile(&json!({"playerId": "me", "displayName": "pt", "isPublic": true, "createdAt": "2026-12-30T02:40:52.757Z",
            "equippedCosmetics": {"title": "regular", "frame": "ember"}}));
        assert!(public.public && !public.hidden());
        assert_eq!(public.seen_by_others(), Lookup::Equipped(worn(Some("regular"), Some("ember"))));
        // A saved but private profile: worn, and seen by nobody.
        let private = Outfit { public: false, ..public.clone() };
        assert_eq!(private.seen_by_others(), Lookup::Plain);
        assert!(private.hidden());
        // No saved profile: the server's stand-in is private and wears nothing.
        let unsaved = Outfit::from_profile(&json!({"playerId": "me", "displayName": "pt_x", "bio": "", "isPublic": false, "featuredBadgeIds": [],
            "equippedCosmetics": {"title": null, "frame": null}}));
        assert_eq!(unsaved.seen_by_others(), Lookup::Plain);
        assert!(!unsaved.hidden(), "nothing worn, nothing hidden");
        // A missing or odd visibility is private.
        assert!(!Outfit::from_profile(&json!({"equippedCosmetics": {"title": "regular", "frame": null}})).public);
        assert!(!Outfit::from_profile(&json!({"isPublic": "yes"})).public);

        // Through the store: the own entry is what others see and follows
        // visibility and equips without another read.
        let mut store = Store::default();
        store.claim(Some("me".to_string()));
        assert!(!store.set_own("me", private.clone()) || store.wardrobe.ask("me", 0.0) == (Lookup::Plain, false));
        assert_eq!(store.wardrobe.ask("me", 1.0), (Lookup::Plain, false), "private: plain at the own seat too");
        // The profile is made public.
        assert!(store.set_own("me", Outfit { public: true, ..private.clone() }));
        assert_eq!(store.wardrobe.ask("me", 2.0).0, Lookup::Equipped(worn(Some("regular"), Some("ember"))));
        // The frame is taken off.
        assert!(store.set_own("me", Outfit { worn: worn(Some("regular"), None), public: true }));
        assert_eq!(store.wardrobe.ask("me", 3.0).0.frame(), None);
        // Made private again.
        assert!(store.set_own("me", Outfit { worn: worn(Some("regular"), None), public: false }));
        assert_eq!(store.wardrobe.ask("me", 4.0), (Lookup::Plain, false));
        // Changing what is worn while private changes nothing others see.
        assert!(!store.set_own("me", Outfit { worn: worn(None, Some("ember")), public: false }));
        assert_eq!(store.wardrobe.started, 0, "none of this asked the server");
        // Another account: nothing of it is left.
        store.claim(Some("other".to_string()));
        assert!(store.own.is_none() && store.wardrobe.entries.is_empty());
    }

    #[test]
    fn the_own_entry_follows_an_equip_without_a_request() {
        let mut wardrobe = Wardrobe::default();
        wardrobe.claim(Some("me".to_string()));
        wardrobe.ask("me", 0.0);
        wardrobe.settle(Some("me"), "me", Read::Worn(Equipped::default()), 1.0);
        assert_eq!(wardrobe.ask("me", 2.0), (Lookup::Plain, false));
        // The answer of a successful equip is recorded as the own entry.
        assert!(wardrobe.note("me", worn(Some("regular"), Some("ember"))));
        let (lookup, start) = wardrobe.ask("me", 3.0);
        assert!(!start);
        assert_eq!(lookup, Lookup::Equipped(worn(Some("regular"), Some("ember"))));
        // The same again changes nothing (no event); clearing both is plain.
        assert!(!wardrobe.note("me", worn(Some("regular"), Some("ember"))));
        assert!(wardrobe.note("me", Equipped::default()));
        assert_eq!(wardrobe.ask("me", 4.0), (Lookup::Plain, false));
        // Noting before anyone asked means nobody has to ask.
        assert!(wardrobe.note("p5", worn(None, Some("tidal"))));
        assert_eq!(wardrobe.ask("p5", 5.0).1, false);
        assert_eq!(wardrobe.started, 1);
    }
}
