// Player progression: experience, levels, achievements and the badge
// showcase. Experience and badges are cosmetic. They are never chips, value
// or standing, and nothing here may present them as such.
//
// Shapes read from the backend source and recorded from staging (release
// 6abc2c07bc1e):
//
// * `GET /api/achievements` (public) answers `{version, maxFeatured, xp:
//   {cashHands, cashWins, tournamentsPlayed, tournamentsPaid,
//   tournamentsWon}, levelStep, achievements: [{id, name, description,
//   metric, target, rarity}]}`. Every rule (experience per event, the level
//   step, how many badges may be featured) is read from here.
// * `GET /api/players/me/progression` answers `{version, xp, level,
//   levelStartXp, nextLevelXp, xpToNextLevel, totals: {cashHands, cashWins,
//   tournamentsPlayed, tournamentsPaid, tournamentsWon, leagueEvents,
//   leagueWins, seasonTitles}, achievements: [{...catalog entry, current,
//   remaining, unlocked, unlockedAt (ms or null), imported}],
//   unlockedCount, milestones: [the next unearned entry of each metric]}`;
//   503 `PROGRESSION_UNAVAILABLE`.
// * `GET /api/profiles/me` carries the ordered `featuredBadgeIds`.
// * `PUT /api/profiles/me/badges {badgeIds}` answers `{featuredBadgeIds}`.
//   Each write replaces the list; `[]` clears it. 400 `INVALID_BADGES`
//   (unknown, repeated or too many), 409 `BADGE_LOCKED`, 404
//   `PROFILE_NOT_FOUND` (no editable profile yet, also for `[]`), 503
//   `PROGRESSION_UNAVAILABLE`.
// * `GET /api/profiles/{playerId}/achievements` answers the featured catalog
//   entries of a public profile in order, with no experience and no dates;
//   404 "Profile unavailable" (no code) for a private or missing profile.
//
// An entry earned before tracking began has `unlocked: true, imported:
// true` and a null time. Whether a badge is earned is read from `unlocked`
// alone, never from the time.
//
// HOW OTHER PARTS OF THE APP GET THE LATEST PROGRESSION
//
// * Listen for `PROGRESS_EVENT` ("primo-progress") on the window and, in
//   the listener, `spawn_local(async { my_progression().await })`.
//   `my_progression()` is shared: callers that ask while a read is under
//   way get that read's answer, and callers that ask within
//   `FRESH_MS` of a read get the kept answer, so any number of listeners
//   cost one request per announcement.
// * `latest()` is the kept answer without a request (for a first paint).
// * To say "progress may have changed" (a hand finished, a tournament
//   ended) call `announce()`. It marks the kept answer as out of date and
//   then fires the event. A bare `dispatchEvent` of the event also works,
//   but can be answered from a copy up to `FRESH_MS` old.
// * Nothing private is kept past a sign-out or a change of account.
use std::cell::RefCell;
use std::collections::BTreeMap;

use futures::channel::oneshot;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// Fired on the window when the signed-in player's progression may have
/// changed: a `progression` inbox item arrived, the showcase was changed,
/// or some part of the app called `announce()`.
pub const PROGRESS_EVENT: &str = "primo-progress";

/// A kept answer younger than this is reused without a request, unless
/// `announce()` said it is out of date (milliseconds).
pub const FRESH_MS: f64 = 3_000.0;

fn lenient_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_u64().or_else(|| number.as_f64().map(|n| n.max(0.0) as u64)).unwrap_or(0),
        _ => 0,
    })
}

fn lenient_time<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_f64().filter(|at| *at > 0.0))
}

/// One achievement. The catalog and another player's showcase send the
/// first six members only; the rest describe the signed-in player.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Achievement {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `common`, `rare`, `epic` or `legendary`.
    #[serde(default)]
    pub rarity: String,
    /// The total this badge counts, e.g. `cashHands` or `level`.
    #[serde(default)]
    pub metric: String,
    #[serde(default, deserialize_with = "lenient_count")]
    pub target: u64,
    #[serde(default, deserialize_with = "lenient_count")]
    pub current: u64,
    #[serde(default, deserialize_with = "lenient_count")]
    pub remaining: u64,
    #[serde(default)]
    pub unlocked: bool,
    /// Unix milliseconds. `None` for a locked badge and for one earned
    /// before tracking began; it never decides whether a badge is earned.
    #[serde(default, deserialize_with = "lenient_time")]
    pub unlocked_at: Option<f64>,
    #[serde(default)]
    pub imported: bool,
}

/// Where the signed-in player stands with one badge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BadgeState {
    Locked,
    /// Earned, with the time when the server recorded one.
    Earned(Option<f64>),
    /// Earned from play that predates tracking: there is no date.
    Imported,
}

impl Achievement {
    pub fn state(&self) -> BadgeState {
        match (self.unlocked, self.imported) {
            (false, _) => BadgeState::Locked,
            (true, true) => BadgeState::Imported,
            (true, false) => BadgeState::Earned(self.unlocked_at),
        }
    }

    /// Progress toward the target as a whole percentage, 0 to 100.
    pub fn percent(&self) -> u32 {
        if self.unlocked {
            return 100;
        }
        if self.target == 0 {
            return 0;
        }
        ((self.current.min(self.target) as f64 / self.target as f64) * 100.0).floor() as u32
    }
}

/// The lifetime counts behind the experience and the badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Totals {
    #[serde(deserialize_with = "lenient_count")]
    pub cash_hands: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub cash_wins: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub tournaments_played: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub tournaments_paid: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub tournaments_won: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub league_events: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub league_wins: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub season_titles: u64,
}

/// `GET /api/players/me/progression`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progression {
    #[serde(default, deserialize_with = "lenient_count")]
    pub version: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub level: u64,
    #[serde(deserialize_with = "lenient_count")]
    pub xp: u64,
    #[serde(default, deserialize_with = "lenient_count")]
    pub level_start_xp: u64,
    #[serde(default, deserialize_with = "lenient_count")]
    pub next_level_xp: u64,
    #[serde(default, deserialize_with = "lenient_count")]
    pub xp_to_next_level: u64,
    #[serde(default)]
    pub totals: Totals,
    #[serde(default, deserialize_with = "lenient_count")]
    pub unlocked_count: u64,
    #[serde(default)]
    pub achievements: Vec<Achievement>,
    /// The next unearned badge of each metric.
    #[serde(default)]
    pub milestones: Vec<Achievement>,
}

impl Progression {
    /// How far the level bar is filled, 0.0 to 1.0: `(xp - levelStartXp) /
    /// (nextLevelXp - levelStartXp)`. A level with no span (the server
    /// names no further level) counts as full; numbers that do not fit
    /// are held inside the bar.
    pub fn level_fraction(&self) -> f64 {
        if self.next_level_xp <= self.level_start_xp {
            return 1.0;
        }
        let span = (self.next_level_xp - self.level_start_xp) as f64;
        let into = self.xp.saturating_sub(self.level_start_xp) as f64;
        (into / span).clamp(0.0, 1.0)
    }

    /// The same as a whole percentage; 100 only when the bar is full.
    pub fn level_percent(&self) -> u32 {
        (self.level_fraction() * 100.0).floor() as u32
    }

    /// True when the server names a next level to work toward.
    pub fn has_next_level(&self) -> bool {
        self.next_level_xp > self.level_start_xp
    }

    /// Experience gathered inside the current level, and the level's size.
    pub fn level_span(&self) -> (u64, u64) {
        (self.xp.saturating_sub(self.level_start_xp), self.next_level_xp.saturating_sub(self.level_start_xp))
    }

    /// The earned badges, in catalog order.
    pub fn earned(&self) -> Vec<Achievement> {
        self.achievements.iter().filter(|badge| badge.unlocked).cloned().collect()
    }

    pub fn badge(&self, id: &str) -> Option<&Achievement> {
        self.achievements.iter().find(|badge| badge.id == id)
    }
}

/// `GET /api/achievements`: the rules and every badge there is.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    #[serde(default, deserialize_with = "lenient_count")]
    pub version: u64,
    /// How many badges a profile may feature.
    #[serde(deserialize_with = "lenient_count")]
    pub max_featured: u64,
    /// Experience per counted event, by metric.
    #[serde(default)]
    pub xp: BTreeMap<String, u64>,
    /// Level N to N+1 costs this many times N.
    #[serde(default, deserialize_with = "lenient_count")]
    pub level_step: u64,
    #[serde(default)]
    pub achievements: Vec<Achievement>,
}

impl Catalog {
    pub fn badge(&self, id: &str) -> Option<&Achievement> {
        self.achievements.iter().find(|badge| badge.id == id)
    }

    /// These ids as catalog entries, in the order given; unknown ids are
    /// left out.
    pub fn pick(&self, ids: &[String]) -> Vec<Achievement> {
        ids.iter().filter_map(|id| self.badge(id).cloned()).collect()
    }
}

/// "Common", "Rare", "Epic", "Legendary"; a rarity this client does not
/// know is shown as written.
pub fn rarity_label(rarity: &str) -> String {
    match rarity.trim().to_ascii_lowercase().as_str() {
        "common" => "Common".to_string(),
        "rare" => "Rare".to_string(),
        "epic" => "Epic".to_string(),
        "legendary" => "Legendary".to_string(),
        "" => "Badge".to_string(),
        other => crate::utils::format::field_label(other),
    }
}

/// The class suffix for a rarity: one of the four known ones or `other`.
pub fn rarity_key(rarity: &str) -> &'static str {
    match rarity.trim().to_ascii_lowercase().as_str() {
        "common" => "common",
        "rare" => "rare",
        "epic" => "epic",
        "legendary" => "legendary",
        _ => "other",
    }
}

/// The part of the collection a metric belongs to.
pub fn metric_group(metric: &str) -> &'static str {
    match metric {
        "cashHands" | "cashWins" => "Cash games",
        "tournamentsPlayed" | "tournamentsPaid" | "tournamentsWon" => "Tournaments",
        "leagueEvents" | "leagueWins" | "seasonTitles" => "Club leagues",
        "level" => "Levels",
        _ => "Other",
    }
}

/// The groups in the order the collection shows them.
pub const GROUPS: [&str; 5] = ["Cash games", "Tournaments", "Club leagues", "Levels", "Other"];

/// What a metric counts, for "3 of 10 cash hands".
pub fn metric_label(metric: &str) -> String {
    match metric {
        "cashHands" => "cash hands completed".to_string(),
        "cashWins" => "cash pots won or shared".to_string(),
        "tournamentsPlayed" => "tournaments finished".to_string(),
        "tournamentsPaid" => "tournament prizes".to_string(),
        "tournamentsWon" => "tournaments won".to_string(),
        "leagueEvents" => "league events finished".to_string(),
        "leagueWins" => "league events won".to_string(),
        "seasonTitles" => "league seasons won".to_string(),
        "level" => "level".to_string(),
        other => crate::utils::format::field_label(other).to_lowercase(),
    }
}

// ---------------------------------------------------------------------------
// The shared, kept answers
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    /// The public catalog; it is the same for everyone.
    catalog: Option<Catalog>,
    catalog_waiters: Vec<oneshot::Sender<Result<Catalog, String>>>,
    catalog_loading: bool,
    /// The account the private members below belong to.
    owner: Option<String>,
    latest: Option<Progression>,
    read_at: f64,
    /// Raised by every `announce()`.
    wanted: u64,
    /// The value of `wanted` when the kept answer was asked for.
    have: u64,
    loading: bool,
    waiters: Vec<oneshot::Sender<Result<Progression, String>>>,
}

impl Store {
    /// Drop everything private when the account is not `owner`.
    fn claim(&mut self, owner: Option<String>) {
        if self.owner != owner {
            self.owner = owner;
            self.latest = None;
            self.read_at = 0.0;
            self.have = 0;
            self.wanted = 1;
            self.loading = false;
            self.waiters.clear();
        }
    }

    fn fresh(&self, now: f64) -> Option<Progression> {
        self.latest.clone().filter(|_| self.have == self.wanted && now - self.read_at < FRESH_MS)
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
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

/// Say that the signed-in player's progression may have changed. The kept
/// answer is marked out of date, then `PROGRESS_EVENT` fires.
pub fn announce() {
    store(|store| store.wanted = store.wanted.wrapping_add(1));
    api::notify(PROGRESS_EVENT);
}

/// Drop everything kept about the signed-in player. Called on sign-out and
/// when another account signs in; the service also checks the account on
/// every read.
pub fn forget() {
    store(|store| {
        store.owner = None;
        store.latest = None;
        store.read_at = 0.0;
        store.loading = false;
        store.waiters.clear();
    });
}

/// The kept progression of the signed-in player, without a request.
pub fn latest() -> Option<Progression> {
    let owner = account()?;
    store(|store| store.latest.clone().filter(|_| store.owner.as_deref() == Some(owner.as_str())))
}

/// The kept catalog, without a request.
pub fn known_catalog() -> Option<Catalog> {
    store(|store| store.catalog.clone())
}

/// The name of a badge, when the catalog has been read.
pub fn badge_name(id: &str) -> Option<String> {
    store(|store| store.catalog.as_ref().and_then(|catalog| catalog.badge(id)).map(|badge| badge.name.clone()))
}

/// The public catalog and rules. Read once and kept; concurrent callers
/// share one request.
pub async fn catalog() -> Result<Catalog, PokerError> {
    enum Step {
        Known(Catalog),
        Wait(oneshot::Receiver<Result<Catalog, String>>),
        Load,
    }
    let step = store(|store| {
        if let Some(catalog) = store.catalog.clone() {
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
            let answer = api::get::<Catalog>("/api/achievements", Auth::None).await;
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
            answer
        }
    }
}

/// The words of an error without the variant's prefix, so that a waiter's
/// copy still matches what `api::error_code` remembers.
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

/// The signed-in player's progression. Shared: see the note at the top of
/// this file.
pub async fn my_progression() -> Result<Progression, PokerError> {
    enum Step {
        Known(Progression),
        Wait(oneshot::Receiver<Result<Progression, String>>),
        Load(u64),
    }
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
            let answer = api::get::<Progression>("/api/players/me/progression", Auth::Bearer).await;
            // The account may have changed while the request was out.
            if account().as_deref() != Some(owner.as_str()) {
                forget();
                return Err(signed_out());
            }
            let waiters = store(|store| {
                if store.owner.as_deref() != Some(owner.as_str()) {
                    return Vec::new();
                }
                store.loading = false;
                if let Ok(progression) = &answer {
                    store.latest = Some(progression.clone());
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

fn ids_from(value: &Value) -> Vec<String> {
    value
        .get("featuredBadgeIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The signed-in player's showcase as `GET /api/profiles/me` states it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MyShowcase {
    /// Featured badge ids, in order.
    pub ids: Vec<String>,
    /// False while the player has not saved a profile yet: the server then
    /// answers a stand-in without `createdAt`, and refuses badge changes
    /// with `PROFILE_NOT_FOUND`.
    pub has_profile: bool,
    /// Other players see the showcase only on a public profile.
    pub is_public: bool,
}

impl MyShowcase {
    pub fn from_profile(value: &Value) -> Self {
        Self {
            ids: ids_from(value),
            has_profile: value.get("createdAt").is_some_and(|created| !created.is_null()),
            is_public: value.get("isPublic").and_then(Value::as_bool).unwrap_or(false),
        }
    }
}

/// The signed-in player's featured badges and what their profile allows.
/// Always read afresh.
pub async fn my_showcase() -> Result<MyShowcase, PokerError> {
    if account().is_none() {
        forget();
        return Err(signed_out());
    }
    let value: Value = api::get("/api/profiles/me", Auth::Bearer).await?;
    Ok(MyShowcase::from_profile(&value))
}

/// The signed-in player's featured badge ids in order.
pub async fn my_featured() -> Result<Vec<String>, PokerError> {
    Ok(my_showcase().await?.ids)
}

/// Another player's featured badges, in their order. Only a public profile
/// has any: a private or missing profile answers an empty list.
pub async fn featured_badges_of(player_id: &str) -> Result<Vec<Achievement>, PokerError> {
    match api::get::<Vec<Achievement>>(&format!("/api/profiles/{}/achievements", player_id.trim()), Auth::Bearer).await {
        Ok(badges) => Ok(badges),
        Err(error) if api::error_status(&error) == Some(404) => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Replace the signed-in player's featured badges with these, in this
/// order; an empty list clears them. Answers the list the server stored
/// and, when it worked, announces the change (`PROGRESS_EVENT`).
pub async fn set_featured(ids: Vec<String>) -> Result<Vec<String>, PokerError> {
    if account().is_none() {
        forget();
        return Err(signed_out());
    }
    let value: Value = api::put("/api/profiles/me/badges", &json!({ "badgeIds": ids }), Auth::Bearer).await?;
    let stored = if value.get("featuredBadgeIds").is_some() { ids_from(&value) } else { ids };
    api::notify(PROGRESS_EVENT);
    Ok(stored)
}

// ---------------------------------------------------------------------------
// The showcase
// ---------------------------------------------------------------------------

/// Why a selection cannot be sent as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowcaseProblem {
    TooMany(u64),
    Repeated,
    Unknown(String),
    /// The name of a badge that is not earned yet.
    Locked(String),
}

impl ShowcaseProblem {
    pub fn text(&self) -> String {
        match self {
            ShowcaseProblem::TooMany(1) => "You can feature one badge.".to_string(),
            ShowcaseProblem::TooMany(max) => format!("You can feature up to {} badges.", max),
            ShowcaseProblem::Repeated => "Each badge can be featured once.".to_string(),
            ShowcaseProblem::Unknown(_) => "One of these badges no longer exists. Reload and choose again.".to_string(),
            ShowcaseProblem::Locked(name) => format!("{} is not earned yet. Only earned badges can be featured.", name),
        }
    }
}

/// Check a selection against the rules the server applies: at most `max`,
/// no repeats, every id in `badges`, every one earned.
pub fn check_showcase(ids: &[String], badges: &[Achievement], max: u64) -> Result<(), ShowcaseProblem> {
    if ids.len() as u64 > max {
        return Err(ShowcaseProblem::TooMany(max));
    }
    for (index, id) in ids.iter().enumerate() {
        if ids[..index].contains(id) {
            return Err(ShowcaseProblem::Repeated);
        }
        match badges.iter().find(|badge| &badge.id == id) {
            None => return Err(ShowcaseProblem::Unknown(id.clone())),
            Some(badge) if !badge.unlocked => return Err(ShowcaseProblem::Locked(badge.name.clone())),
            Some(_) => {}
        }
    }
    Ok(())
}

/// How the server refused a showcase change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowcaseRefusal {
    /// 400 `INVALID_BADGES`.
    Invalid,
    /// 409 `BADGE_LOCKED`.
    Locked,
    /// 404 `PROFILE_NOT_FOUND`: there is no profile to put badges on yet.
    NoProfile,
    /// 503: try again after reading the account state afresh.
    Unavailable,
    Other,
}

pub fn refusal_from(code: Option<&str>, status: Option<u16>) -> ShowcaseRefusal {
    match (code, status) {
        (Some("INVALID_BADGES"), _) => ShowcaseRefusal::Invalid,
        (Some("BADGE_LOCKED"), _) => ShowcaseRefusal::Locked,
        (Some("PROFILE_NOT_FOUND"), _) => ShowcaseRefusal::NoProfile,
        (Some("PROGRESSION_UNAVAILABLE"), _) | (_, Some(503)) => ShowcaseRefusal::Unavailable,
        _ => ShowcaseRefusal::Other,
    }
}

/// Classify the error of `set_featured` (ask right after it failed).
pub fn refusal_of(error: &PokerError) -> ShowcaseRefusal {
    refusal_from(api::error_code(error).as_deref(), api::error_status(error))
}

/// True for the 503 of a progression read.
pub fn is_unavailable(error: &PokerError) -> bool {
    refusal_of(error) == ShowcaseRefusal::Unavailable
}

// ---------------------------------------------------------------------------
// The inbox notice
// ---------------------------------------------------------------------------

/// The `detail` of a `progression` inbox item. A season-title notice has
/// `badges` and `levelUp` only.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notice {
    pub xp: Option<u64>,
    pub level: Option<u64>,
    pub level_up: bool,
    pub badges: Vec<String>,
    /// Challenge occurrences completed (`detail.challengeCompletions`), as
    /// `(objective id, startsAt)`, each once.
    pub challenges: Vec<(String, i64)>,
    /// Cosmetics newly unlocked (`detail.cosmeticIds`).
    pub cosmetics: Vec<String>,
}

impl Notice {
    pub fn from_detail(detail: &Value) -> Self {
        let count = |key: &str| detail.get(key).and_then(Value::as_u64);
        Self {
            xp: count("xp"),
            level: count("level").filter(|level| *level > 0),
            level_up: detail.get("levelUp").and_then(Value::as_bool).unwrap_or(false),
            badges: detail
                .get("badges")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
            challenges: {
                let mut seen = Vec::<(String, i64)>::new();
                for entry in detail.get("challengeCompletions").and_then(Value::as_array).into_iter().flatten() {
                    let Some(id) = entry.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else { continue };
                    let key = (id.to_string(), entry.get("startsAt").and_then(Value::as_f64).unwrap_or(0.0) as i64);
                    if !seen.contains(&key) {
                        seen.push(key);
                    }
                }
                seen
            },
            cosmetics: {
                let mut seen = Vec::<String>::new();
                for id in detail.get("cosmeticIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    if !id.is_empty() && !seen.iter().any(|known| known == id) {
                        seen.push(id.to_string());
                    }
                }
                seen
            },
        }
    }

    /// True when the notice is about challenges or rewards and neither a
    /// level nor a badge.
    pub fn only_challenges(&self) -> bool {
        (!self.challenges.is_empty() || !self.cosmetics.is_empty()) && !self.level_up && self.badges.is_empty()
    }

    /// The notice as plain sentences. `name` turns a badge id into its
    /// catalog name, when the catalog is known; challenges and rewards are
    /// named from the challenge catalog the same way.
    pub fn text(&self, name: impl Fn(&str) -> Option<String>) -> String {
        use crate::services::challenge_service;
        self.text_with(name, challenge_service::objective_name, challenge_service::cosmetic_label)
    }

    /// `text` with every name source given: `badge` and `challenge` answer
    /// a name, `cosmetic` a label such as "Ember frame".
    pub fn text_with(
        &self,
        name: impl Fn(&str) -> Option<String>,
        challenge: impl Fn(&str) -> Option<String>,
        cosmetic: impl Fn(&str) -> Option<String>,
    ) -> String {
        let mut parts = Vec::new();
        if self.level_up {
            parts.push(match self.level {
                Some(level) => format!("You reached level {}.", level),
                None => "You reached a new level.".to_string(),
            });
        }
        if !self.badges.is_empty() {
            let names: Vec<String> = self.badges.iter().filter_map(|id| name(id)).collect();
            parts.push(if names.len() == self.badges.len() {
                match names.as_slice() {
                    [one] => format!("You earned the badge {}.", one),
                    many => format!("You earned {} badges: {}.", many.len(), many.join(", ")),
                }
            } else if self.badges.len() == 1 {
                "You earned a new badge.".to_string()
            } else {
                format!("You earned {} new badges.", self.badges.len())
            });
        }
        if !self.challenges.is_empty() {
            let names: Vec<String> = self.challenges.iter().filter_map(|(id, _)| challenge(id)).collect();
            parts.push(if names.len() == self.challenges.len() {
                match names.as_slice() {
                    [one] => format!("You completed the challenge {}.", one),
                    many => format!("You completed {} challenges: {}.", many.len(), many.join(", ")),
                }
            } else if self.challenges.len() == 1 {
                "You completed a challenge.".to_string()
            } else {
                format!("You completed {} challenges.", self.challenges.len())
            });
        }
        if !self.cosmetics.is_empty() {
            let labels: Vec<String> = self.cosmetics.iter().filter_map(|id| cosmetic(id)).collect();
            parts.push(if labels.len() == self.cosmetics.len() {
                match labels.as_slice() {
                    [one] => format!("You unlocked the {}.", one),
                    many => format!("You unlocked {} rewards: {}.", many.len(), many.join(", ")),
                }
            } else if self.cosmetics.len() == 1 {
                "You unlocked a new reward.".to_string()
            } else {
                format!("You unlocked {} new rewards.", self.cosmetics.len())
            });
        }
        if parts.is_empty() {
            "Your progress was updated.".to_string()
        } else {
            parts.join(" ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_notice_can_carry_a_level_badges_challenges_and_rewards() {
        let detail = json!({"xp": 110, "level": 2, "levelUp": true, "badges": ["first-hand", "first-win"],
            "challengeCompletions": [{"id": "daily-deal", "startsAt": 1798588800000u64}, {"id": "weekly-hands", "startsAt": 1798416000000u64},
                {"id": "daily-deal", "startsAt": 1798588800000u64}],
            "cosmeticIds": ["regular", "tidal", "stargazer", "regular"]});
        let notice = Notice::from_detail(&detail);
        assert_eq!(notice.challenges, vec![("daily-deal".to_string(), 1798588800000), ("weekly-hands".to_string(), 1798416000000)], "each occurrence once");
        assert_eq!(notice.cosmetics, ids(&["regular", "tidal", "stargazer"]));
        assert!(!notice.only_challenges());
        let badge = |id: &str| Some(id.to_uppercase());
        let challenge = |id: &str| Some(match id { "daily-deal" => "First deal", _ => "Ten hands" }.to_string());
        let cosmetic = |id: &str| Some(match id { "regular" => "Table Regular title", "tidal" => "Tidal frame", _ => "Stargazer title" }.to_string());
        assert_eq!(
            notice.text_with(badge, challenge, cosmetic),
            "You reached level 2. You earned 2 badges: FIRST-HAND, FIRST-WIN. You completed 2 challenges: First deal, Ten hands. You unlocked 3 rewards: Table Regular title, Tidal frame, Stargazer title."
        );
        // Without the catalogs everything is counted, never an error or an id.
        let none = |_: &str| None::<String>;
        assert_eq!(
            notice.text_with(none, none, none),
            "You reached level 2. You earned 2 new badges. You completed 2 challenges. You unlocked 3 new rewards."
        );
        // The same occurrence next day is another one.
        let two_days = Notice::from_detail(&json!({"challengeCompletions": [{"id": "daily-deal", "startsAt": 1}, {"id": "daily-deal", "startsAt": 2}]}));
        assert_eq!(two_days.challenges.len(), 2);
        // A challenge alone, as recorded from staging; the reward was already owned so none is listed.
        let alone = Notice::from_detail(&json!({"xp": 20, "level": 1, "levelUp": false, "badges": [], "challengeCompletions": [{"id": "daily-pots", "startsAt": 1798588800000u64}], "cosmeticIds": ["ember"]}));
        assert!(alone.only_challenges());
        assert_eq!(alone.text_with(none, |_| Some("Double up".to_string()), |_| Some("Ember frame".to_string())), "You completed the challenge Double up. You unlocked the Ember frame.");
        let owned = Notice::from_detail(&json!({"challengeCompletions": [{"id": "daily-pots", "startsAt": 5}], "cosmeticIds": []}));
        assert_eq!(owned.text_with(none, none, none), "You completed a challenge.");
        // Older notices have neither member.
        let old = Notice::from_detail(&json!({"xp": 100, "level": 2, "levelUp": true, "badges": []}));
        assert!(old.challenges.is_empty() && old.cosmetics.is_empty() && !old.only_challenges());
        assert_eq!(old.text_with(none, none, none), "You reached level 2.");
    }

    fn progression(xp: u64, start: u64, next: u64) -> Progression {
        Progression { level: 1, xp, level_start_xp: start, next_level_xp: next, ..Progression::default() }
    }

    fn badge(id: &str, unlocked: bool) -> Achievement {
        Achievement { id: id.to_string(), name: id.to_uppercase(), unlocked, ..Achievement::default() }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn catalog_as_recorded_from_staging() {
        let catalog: Catalog = serde_json::from_value(json!({
            "version": 1, "maxFeatured": 3,
            "xp": {"cashHands": 5, "cashWins": 5, "tournamentsPlayed": 30, "tournamentsPaid": 10, "tournamentsWon": 60},
            "levelStep": 100,
            "achievements": [
                {"id": "first-hand", "name": "Welcome to the Table", "description": "Complete a cash hand", "metric": "cashHands", "target": 1, "rarity": "common"},
                {"id": "ten-titles", "name": "Trophy Cabinet", "description": "Win 10 tournaments", "metric": "tournamentsWon", "target": 10, "rarity": "legendary"}
            ]
        }))
        .unwrap();
        assert_eq!(catalog.max_featured, 3);
        assert_eq!(catalog.level_step, 100);
        assert_eq!(catalog.xp.get("tournamentsWon"), Some(&60));
        assert_eq!(catalog.badge("ten-titles").unwrap().rarity, "legendary");
        assert!(!catalog.achievements[0].unlocked);
        assert_eq!(catalog.pick(&ids(&["ten-titles", "gone", "first-hand"])).len(), 2);
        assert_eq!(catalog.pick(&ids(&["ten-titles", "first-hand"]))[0].id, "ten-titles");
    }

    #[test]
    fn catalog_needs_its_featured_limit() {
        assert!(serde_json::from_value::<Catalog>(json!({"version": 1, "achievements": []})).is_err());
    }

    #[test]
    fn progression_as_recorded_from_staging() {
        let read: Progression = serde_json::from_value(json!({
            "version": 1, "xp": 0, "level": 1, "levelStartXp": 0, "nextLevelXp": 100, "xpToNextLevel": 100,
            "totals": {"cashHands": 0, "cashWins": 0, "tournamentsPlayed": 0, "tournamentsPaid": 0, "tournamentsWon": 0, "leagueEvents": 0, "leagueWins": 0, "seasonTitles": 0},
            "achievements": [{"id": "first-hand", "name": "Welcome to the Table", "description": "Complete a cash hand", "metric": "cashHands", "target": 1, "rarity": "common", "current": 0, "remaining": 1, "unlocked": false, "unlockedAt": null, "imported": false}],
            "unlockedCount": 0,
            "milestones": [{"id": "first-hand", "name": "Welcome to the Table", "description": "Complete a cash hand", "metric": "cashHands", "target": 1, "rarity": "common", "current": 0, "remaining": 1, "unlocked": false, "unlockedAt": null, "imported": false}]
        }))
        .unwrap();
        assert_eq!((read.level, read.xp, read.xp_to_next_level), (1, 0, 100));
        assert_eq!(read.achievements[0].state(), BadgeState::Locked);
        assert_eq!(read.milestones.len(), 1);
        assert!(read.earned().is_empty());
        assert_eq!(read.level_percent(), 0);
    }

    #[test]
    fn a_newer_server_may_add_members_and_totals() {
        let read: Progression = serde_json::from_value(json!({
            "level": 2, "xp": 130, "levelStartXp": 100, "nextLevelXp": 300, "xpToNextLevel": 170,
            "totals": {"cashHands": 26, "somethingNew": 4}, "prestige": 1,
            "achievements": [{"id": "x", "tier": 2}]
        }))
        .unwrap();
        assert_eq!(read.totals.cash_hands, 26);
        assert_eq!(read.totals.season_titles, 0);
        assert_eq!(read.achievements[0].name, "");
    }

    #[test]
    fn level_bar_follows_the_documented_formula() {
        assert_eq!(progression(0, 0, 100).level_fraction(), 0.0);
        assert_eq!(progression(25, 0, 100).level_fraction(), 0.25);
        assert_eq!(progression(130, 100, 300).level_fraction(), 0.15);
        assert_eq!(progression(130, 100, 300).level_percent(), 15);
        assert_eq!(progression(299, 100, 300).level_percent(), 99);
        assert_eq!(progression(130, 100, 300).level_span(), (30, 200));
    }

    #[test]
    fn level_bar_never_divides_by_zero_or_leaves_the_bar() {
        // No further level: start and next are the same.
        let top = progression(1000, 1000, 1000);
        assert_eq!(top.level_fraction(), 1.0);
        assert_eq!(top.level_percent(), 100);
        assert!(!top.has_next_level());
        // Members missing altogether.
        assert_eq!(progression(50, 0, 0).level_fraction(), 1.0);
        // Next below start.
        assert_eq!(progression(50, 300, 100).level_fraction(), 1.0);
        // Experience outside the level it is said to be in.
        assert_eq!(progression(50, 100, 300).level_fraction(), 0.0);
        assert_eq!(progression(900, 100, 300).level_fraction(), 1.0);
        assert!(progression(50, 100, 300).level_fraction().is_finite());
    }

    #[test]
    fn earned_state_comes_from_the_flags_never_the_time() {
        let imported: Achievement = serde_json::from_value(json!({
            "id": "ten-hands", "unlocked": true, "unlockedAt": null, "imported": true
        }))
        .unwrap();
        assert_eq!(imported.state(), BadgeState::Imported);
        assert_eq!(imported.percent(), 100);

        let dated: Achievement =
            serde_json::from_value(json!({"id": "a", "unlocked": true, "unlockedAt": 1798560000000u64, "imported": false})).unwrap();
        assert_eq!(dated.state(), BadgeState::Earned(Some(1798560000000.0)));

        // Earned with no time and not marked imported: still earned.
        let undated: Achievement = serde_json::from_value(json!({"id": "a", "unlocked": true, "unlockedAt": null})).unwrap();
        assert_eq!(undated.state(), BadgeState::Earned(None));

        // A time on a locked entry does not unlock it.
        let locked: Achievement =
            serde_json::from_value(json!({"id": "a", "unlocked": false, "unlockedAt": 1798560000000u64, "target": 10, "current": 3})).unwrap();
        assert_eq!(locked.state(), BadgeState::Locked);
        assert_eq!(locked.percent(), 30);

        // An imported flag on a locked entry does not unlock it either.
        let odd: Achievement = serde_json::from_value(json!({"id": "a", "unlocked": false, "imported": true})).unwrap();
        assert_eq!(odd.state(), BadgeState::Locked);
    }

    #[test]
    fn badge_progress_stays_inside_its_bar() {
        let over = Achievement { target: 10, current: 25, ..Achievement::default() };
        assert_eq!(over.percent(), 100);
        let none = Achievement { target: 0, current: 3, ..Achievement::default() };
        assert_eq!(none.percent(), 0);
    }

    #[test]
    fn showcase_selection_is_checked_like_the_server_checks_it() {
        let badges = vec![badge("a", true), badge("b", true), badge("c", true), badge("d", true), badge("e", false)];
        assert_eq!(check_showcase(&[], &badges, 3), Ok(()));
        assert_eq!(check_showcase(&ids(&["c", "a", "b"]), &badges, 3), Ok(()));
        assert_eq!(check_showcase(&ids(&["a", "b", "c", "d"]), &badges, 3), Err(ShowcaseProblem::TooMany(3)));
        assert_eq!(check_showcase(&ids(&["a", "a"]), &badges, 3), Err(ShowcaseProblem::Repeated));
        assert_eq!(check_showcase(&ids(&["a", "zz"]), &badges, 3), Err(ShowcaseProblem::Unknown("zz".to_string())));
        assert_eq!(check_showcase(&ids(&["e"]), &badges, 3), Err(ShowcaseProblem::Locked("E".to_string())));
        // The limit is the catalog's, whatever it says.
        assert_eq!(check_showcase(&ids(&["a", "b"]), &badges, 1), Err(ShowcaseProblem::TooMany(1)));
        assert_eq!(check_showcase(&ids(&["a", "b", "c", "d"]), &badges, 5), Ok(()));
        assert_eq!(check_showcase(&ids(&["a"]), &badges, 0), Err(ShowcaseProblem::TooMany(0)));
    }

    #[test]
    fn showcase_refusals_by_code_then_status() {
        assert_eq!(refusal_from(Some("INVALID_BADGES"), Some(400)), ShowcaseRefusal::Invalid);
        assert_eq!(refusal_from(Some("BADGE_LOCKED"), Some(409)), ShowcaseRefusal::Locked);
        assert_eq!(refusal_from(Some("PROFILE_NOT_FOUND"), Some(404)), ShowcaseRefusal::NoProfile);
        assert_eq!(refusal_from(Some("PROGRESSION_UNAVAILABLE"), Some(503)), ShowcaseRefusal::Unavailable);
        assert_eq!(refusal_from(None, Some(503)), ShowcaseRefusal::Unavailable);
        assert_eq!(refusal_from(None, Some(404)), ShowcaseRefusal::Other);
        assert_eq!(refusal_from(None, None), ShowcaseRefusal::Other);
    }

    #[test]
    fn notice_text_for_badges_and_levels() {
        let names = |id: &str| match id {
            "first-tournament" => Some("On the Board".to_string()),
            "first-prize" => Some("In the Money".to_string()),
            "tournament-winner" => Some("Champion".to_string()),
            _ => None,
        };
        let notice = Notice::from_detail(&json!({
            "xp": 100, "level": 2, "levelUp": true, "badges": ["first-tournament", "first-prize", "tournament-winner"]
        }));
        assert_eq!(notice.xp, Some(100));
        assert_eq!(
            notice.text(names),
            "You reached level 2. You earned 3 badges: On the Board, In the Money, Champion."
        );
        let one = Notice::from_detail(&json!({"xp": 5, "level": 1, "levelUp": false, "badges": ["first-prize"]}));
        assert_eq!(one.text(names), "You earned the badge In the Money.");
        // A season title: no experience, no level.
        let season = Notice::from_detail(&json!({"badges": ["season-champion"], "levelUp": false}));
        assert_eq!(season.level, None);
        assert_eq!(season.text(names), "You earned a new badge.");
        assert_eq!(season.text(|_| Some("Season Champion".to_string())), "You earned the badge Season Champion.");
        let level_only = Notice::from_detail(&json!({"xp": 300, "level": 3, "levelUp": true, "badges": []}));
        assert_eq!(level_only.text(names), "You reached level 3.");
        // Two badges, one unknown to this client: no half-named list.
        let mixed = Notice::from_detail(&json!({"badges": ["first-prize", "brand-new"]}));
        assert_eq!(mixed.text(names), "You earned 2 new badges.");
        assert_eq!(Notice::from_detail(&json!(null)).text(names), "Your progress was updated.");
        assert_eq!(Notice::from_detail(&json!({"levelUp": true})).text(names), "You reached a new level.");
    }

    #[test]
    fn the_store_drops_private_progress_with_the_account() {
        let mut store = Store::default();
        store.claim(Some("one".to_string()));
        store.latest = Some(progression(5, 0, 100));
        store.read_at = 1_000.0;
        store.have = store.wanted;
        assert!(store.fresh(1_500.0).is_some());
        // Too old.
        assert!(store.fresh(1_000.0 + FRESH_MS).is_none());
        // Announced since it was read.
        store.wanted += 1;
        assert!(store.fresh(1_500.0).is_none());
        // The same account keeps what it has.
        store.claim(Some("one".to_string()));
        assert!(store.latest.is_some());
        // Another account, or none, starts empty.
        store.claim(Some("two".to_string()));
        assert!(store.latest.is_none());
        store.latest = Some(progression(5, 0, 100));
        store.claim(None);
        assert!(store.latest.is_none());
    }

    #[test]
    fn showcase_of_a_saved_and_of_a_missing_profile() {
        // Recorded from staging for an account without a profile.
        let none = MyShowcase::from_profile(&json!({
            "playerId": "c09b74c3-105d-4a0c-9cbb-49b0a6db86f6", "displayName": "pt_x", "bio": "", "isPublic": false, "featuredBadgeIds": []
        }));
        assert_eq!(none, MyShowcase { ids: vec![], has_profile: false, is_public: false });
        let saved = MyShowcase::from_profile(&json!({
            "playerId": "p", "displayName": "pt x", "bio": "", "isPublic": true, "createdAt": "2026-12-29T15:00:00.000Z",
            "updatedAt": "2026-12-29T15:00:00.000Z", "featuredBadgeIds": ["first-win", "first-hand"]
        }));
        assert_eq!(saved, MyShowcase { ids: ids(&["first-win", "first-hand"]), has_profile: true, is_public: true });
        // An older server without the member: nothing featured.
        assert!(MyShowcase::from_profile(&json!({"createdAt": 5})).ids.is_empty());
    }

    #[test]
    fn labels() {
        assert_eq!(rarity_label("legendary"), "Legendary");
        assert_eq!(rarity_key("EPIC"), "epic");
        assert_eq!(rarity_key("mythic"), "other");
        assert_eq!(metric_group("seasonTitles"), "Club leagues");
        assert_eq!(metric_group("level"), "Levels");
        assert_eq!(metric_group("somethingNew"), "Other");
        assert!(GROUPS.contains(&metric_group("cashWins")));
    }
}
