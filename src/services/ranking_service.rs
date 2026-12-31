// Competitive rankings and seasons (`/api/rankings*`). Rankings are a
// performance score for public games in a calendar quarter. They never
// change a wallet, stakes, seats, matchmaking, XP, prizes or cosmetics, and
// the statistics leaderboards and club seasons are separate things.
//
// Shapes recorded from the staging server (release fcb515feaebb):
//
// * `GET /rankings/seasons` answers `{serverTime, seasons: [{id, startsAt,
//   scoringStartsAt, endsAt, locksAt, state}] (newest first), rules:
//   {version, baseline, requiredOpponents, cash: {required, prior, capBB},
//   tournament: {required, prior}, tiers: [{name, minimum}]}}`.
// * `GET /rankings?season=&ladder=&limit=&offset=` answers `{season,
//   ladder, entries: [{playerId, displayName, games, rating, tier, rank}],
//   pagination: {total, limit, offset, nextOffset}}`.
// * `GET /rankings/me?season=&ladder=` answers `{season, ladder, rating,
//   tier (null while provisional), games, qualified, remainingGames,
//   remainingOpponents, recentRatings, rank, optedIn, publicProfile,
//   finalRank, champion}`.
// * `POST /rankings/visibility {season, visible}` answers `{season,
//   visible}`; one choice covers both ladders of that season.
// * 400 `INVALID_RANKING_INPUT`, 404 `SEASON_NOT_FOUND`, 409
//   `PUBLIC_PROFILE_REQUIRED`, 409 `SEASON_CLOSED`, 429
//   `RATE_LIMIT_EXCEEDED` with `Retry-After` (30 requests a minute across
//   the routes), 503.
//
// Nothing is kept between pages: a board holds other players' names, and
// after a failed read none of them may stay on screen.
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// Entries per page of a board (the server allows 1 to 50).
pub const PAGE: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ladder {
    #[default]
    Cash,
    Tournament,
}

impl Ladder {
    pub const ALL: [Ladder; 2] = [Ladder::Cash, Ladder::Tournament];

    pub fn wire(self) -> &'static str {
        match self {
            Ladder::Cash => "cash",
            Ladder::Tournament => "tournament",
        }
    }

    pub fn from_wire(text: &str) -> Option<Self> {
        Ladder::ALL.into_iter().find(|ladder| ladder.wire() == text)
    }

    pub fn label(self) -> &'static str {
        match self {
            Ladder::Cash => "Cash games",
            Ladder::Tournament => "Tournaments",
        }
    }

    /// What one counted result is called: "hand" / "tournament".
    pub fn unit(self, count: u32) -> &'static str {
        match (self, count == 1) {
            (Ladder::Cash, true) => "hand",
            (Ladder::Cash, false) => "hands",
            (Ladder::Tournament, true) => "tournament",
            (Ladder::Tournament, false) => "tournaments",
        }
    }
}

/// Where a season is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeasonState {
    /// Scoring is open.
    Active,
    /// The quarter is over; late results still reach it until `locks_at`.
    Settling,
    /// Any other word (a finished, frozen season): shown as final.
    Closed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Season {
    pub id: String,
    pub starts_at: i64,
    /// When results began to count (later than the start for the first season).
    pub scoring_starts_at: i64,
    /// Exclusive.
    pub ends_at: i64,
    pub locks_at: i64,
    pub state: SeasonState,
}

impl Season {
    pub fn parse(value: &Value) -> Option<Self> {
        let starts_at = value.get("startsAt")?.as_i64()?;
        let ends_at = value.get("endsAt")?.as_i64()?;
        Some(Self {
            id: value.get("id")?.as_str()?.to_string(),
            starts_at,
            scoring_starts_at: value.get("scoringStartsAt").and_then(Value::as_i64).unwrap_or(starts_at),
            ends_at,
            locks_at: value.get("locksAt").and_then(Value::as_i64).unwrap_or(ends_at),
            state: match value.get("state").and_then(Value::as_str).unwrap_or_default() {
                "active" => SeasonState::Active,
                "settling" => SeasonState::Settling,
                other => SeasonState::Closed(other.to_string()),
            },
        })
    }

    pub fn is_active(&self) -> bool {
        self.state == SeasonState::Active
    }

    /// "2026 Q4" from "2026-Q4"; anything else as it is.
    pub fn label(&self) -> String {
        season_label(&self.id)
    }

    pub fn state_text(&self) -> &'static str {
        match self.state {
            SeasonState::Active => "In progress",
            SeasonState::Settling => "Ended; late results are still being counted",
            SeasonState::Closed(_) => "Final",
        }
    }
}

pub fn season_label(id: &str) -> String {
    match id.split_once("-Q") {
        Some((year, quarter)) if year.len() == 4 && quarter.len() == 1 => format!("{} Q{}", year, quarter),
        _ => id.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier {
    pub name: String,
    pub minimum: i64,
}

impl Tier {
    pub fn label(&self) -> String {
        tier_label(&self.name)
    }
}

/// "gold" → "Gold". Names come from the catalog and are only capitalised.
pub fn tier_label(name: &str) -> String {
    let mut letters = name.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LadderRules {
    /// Results needed to qualify.
    pub required: u32,
    /// Neutral results mixed into the average.
    pub prior: u32,
    /// Cash only: the cap on one hand's result, in big blinds.
    pub cap_bb: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rules {
    pub version: u32,
    pub baseline: i64,
    pub required_opponents: u32,
    pub cash: LadderRules,
    pub tournament: LadderRules,
    /// As listed by the server (lowest floor first).
    pub tiers: Vec<Tier>,
}

impl Rules {
    fn parse(value: &Value) -> Self {
        let ladder = |key: &str| {
            let rules = value.get(key);
            let number = |name: &str| rules.and_then(|rules| rules.get(name)).and_then(Value::as_u64).map(|n| n as u32);
            LadderRules { required: number("required").unwrap_or(0), prior: number("prior").unwrap_or(0), cap_bb: number("capBB") }
        };
        Self {
            version: value.get("version").and_then(Value::as_u64).unwrap_or(0) as u32,
            baseline: value.get("baseline").and_then(Value::as_i64).unwrap_or(0),
            required_opponents: value.get("requiredOpponents").and_then(Value::as_u64).unwrap_or(0) as u32,
            cash: ladder("cash"),
            tournament: ladder("tournament"),
            tiers: value
                .get("tiers")
                .and_then(Value::as_array)
                .map(|tiers| {
                    tiers
                        .iter()
                        .filter_map(|tier| Some(Tier { name: tier.get("name")?.as_str()?.to_string(), minimum: tier.get("minimum")?.as_i64()? }))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    pub fn ladder(&self, ladder: Ladder) -> LadderRules {
        match ladder {
            Ladder::Cash => self.cash,
            Ladder::Tournament => self.tournament,
        }
    }

    /// "10 hands against at least 3 different opponents".
    pub fn requirement(&self, ladder: Ladder) -> String {
        let rules = self.ladder(ladder);
        format!(
            "{} {} against at least {} different {}",
            rules.required,
            match ladder {
                Ladder::Cash => ladder.unit(rules.required).to_string(),
                Ladder::Tournament => format!("completed {}", ladder.unit(rules.required)),
            },
            self.required_opponents,
            if self.required_opponents == 1 { "opponent" } else { "opponents" },
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub server_time: i64,
    /// Newest first: the first one is the current season.
    pub seasons: Vec<Season>,
    pub rules: Rules,
}

impl Catalog {
    pub fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            server_time: value.get("serverTime").and_then(Value::as_i64).unwrap_or(0),
            seasons: value.get("seasons")?.as_array()?.iter().filter_map(Season::parse).collect(),
            rules: value.get("rules").map(Rules::parse).unwrap_or_default(),
        })
    }

    pub fn season(&self, id: &str) -> Option<&Season> {
        self.seasons.iter().find(|season| season.id == id)
    }
}

/// One public place on a board. Nothing else about the player is known here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub player_id: String,
    pub display_name: String,
    pub games: u32,
    pub rating: i64,
    pub tier: Option<String>,
    /// From the server; equal ratings share one.
    pub rank: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub season: Season,
    pub ladder: Ladder,
    /// In the server's order.
    pub entries: Vec<Entry>,
    pub total: u32,
    pub limit: u32,
    pub offset: u32,
    pub next_offset: Option<u32>,
}

impl Board {
    pub fn parse(value: &Value) -> Option<Self> {
        let entries = value
            .get("entries")?
            .as_array()?
            .iter()
            .filter_map(|entry| {
                Some(Entry {
                    player_id: entry.get("playerId")?.as_str()?.to_string(),
                    display_name: entry.get("displayName").and_then(Value::as_str).unwrap_or_default().to_string(),
                    games: entry.get("games").and_then(Value::as_u64).unwrap_or(0) as u32,
                    rating: entry.get("rating")?.as_i64()?,
                    tier: entry.get("tier").and_then(Value::as_str).map(str::to_string),
                    rank: entry.get("rank")?.as_u64()? as u32,
                })
            })
            .collect();
        let page = |key: &str| value.pointer(&format!("/pagination/{}", key)).and_then(Value::as_u64).map(|n| n as u32);
        Some(Self {
            season: Season::parse(value.get("season")?)?,
            ladder: Ladder::from_wire(value.get("ladder")?.as_str()?)?,
            entries,
            total: page("total").unwrap_or(0),
            limit: page("limit").unwrap_or(PAGE),
            offset: page("offset").unwrap_or(0),
            next_offset: page("nextOffset"),
        })
    }
}

/// The signed-in player's own, private standing on one ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub season: Season,
    pub ladder: Ladder,
    pub rating: i64,
    pub games: u32,
    /// `None` while provisional.
    pub tier: Option<String>,
    pub qualified: bool,
    pub remaining_games: u32,
    pub remaining_opponents: u32,
    /// The last ten ratings, oldest first.
    pub recent_ratings: Vec<i64>,
    pub public_profile: bool,
    /// The player's own choice to share; not the same as being shown.
    pub opted_in: bool,
    /// A place currently visible to others, if any.
    pub rank: Option<u32>,
    pub final_rank: Option<u32>,
    pub champion: bool,
}

impl Standing {
    pub fn parse(value: &Value) -> Option<Self> {
        let count = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0) as u32;
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            season: Season::parse(value.get("season")?)?,
            ladder: Ladder::from_wire(value.get("ladder")?.as_str()?)?,
            rating: value.get("rating")?.as_i64()?,
            games: count("games"),
            tier: value.get("tier").and_then(Value::as_str).map(str::to_string),
            qualified: flag("qualified"),
            remaining_games: count("remainingGames"),
            remaining_opponents: count("remainingOpponents"),
            recent_ratings: value.get("recentRatings").and_then(Value::as_array).map(|list| list.iter().filter_map(Value::as_i64).collect()).unwrap_or_default(),
            public_profile: flag("publicProfile"),
            opted_in: flag("optedIn"),
            rank: value.get("rank").and_then(Value::as_u64).map(|n| n as u32),
            final_rank: value.get("finalRank").and_then(Value::as_u64).map(|n| n as u32),
            champion: flag("champion"),
        })
    }

    /// What is still missing to qualify, or `None` once qualified.
    pub fn remaining_text(&self) -> Option<String> {
        if self.qualified {
            return None;
        }
        let games = (self.remaining_games > 0).then(|| format!("{} more {}", self.remaining_games, self.ladder.unit(self.remaining_games)));
        let opponents = (self.remaining_opponents > 0).then(|| {
            format!("{} more different {}", self.remaining_opponents, if self.remaining_opponents == 1 { "opponent" } else { "opponents" })
        });
        Some(match (games, opponents) {
            (Some(games), Some(opponents)) => format!("To qualify you still need {} and {}.", games, opponents),
            (Some(games), None) => format!("To qualify you still need {}.", games),
            (None, Some(opponents)) => format!("To qualify you still need {}.", opponents),
            (None, None) => "Not qualified yet. The server will say when you are.".to_string(),
        })
    }

    /// Whether others can see this standing, in words. The player's choice,
    /// the profile's privacy and qualifying are three separate things.
    pub fn sharing_text(&self) -> String {
        match (self.opted_in, self.public_profile, self.qualified, self.rank) {
            (false, _, _, _) => "Private. Only you can see this standing.".to_string(),
            (true, false, _, _) => "You chose to share, but your profile is private, so nothing is shown to others.".to_string(),
            (true, true, false, _) => "You chose to share. A place appears on the board once you qualify.".to_string(),
            (true, true, true, Some(rank)) => format!("Shared. Your place on the board is {}.", ordinal(rank)),
            (true, true, true, None) => "You chose to share, but no place of yours is shown right now.".to_string(),
        }
    }
}

/// "1st", "2nd", "3rd", "11th".
pub fn ordinal(rank: u32) -> String {
    let suffix = match (rank % 10, rank % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{}", rank, suffix)
}

/// Why a request was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// 400 `INVALID_RANKING_INPUT`.
    Invalid,
    /// 404 `SEASON_NOT_FOUND`: the catalog must be read again.
    SeasonNotFound,
    /// 409 `PUBLIC_PROFILE_REQUIRED`.
    PublicProfileRequired,
    /// 409 `SEASON_CLOSED`: sharing can no longer be switched on.
    SeasonClosed,
    /// 429, with the seconds to wait when the server said.
    Busy(Option<u64>),
    /// 503: nothing kept from before may stay on screen.
    Unavailable,
    SignedOut,
    Paused(&'static str),
    Unreachable,
    Other(String),
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Refusal::Invalid => "The server did not accept this request as this app sent it. Nothing was changed. Reload the page and try again.".to_string(),
            Refusal::SeasonNotFound => "That season is no longer available. The list of seasons has been read again; choose one of them.".to_string(),
            Refusal::PublicProfileRequired => "Sharing needs a public profile, and yours is private. Nothing was shared. If you want to share, make your profile public in the profile privacy setting first; that is your choice and this page does not change it.".to_string(),
            Refusal::SeasonClosed => "This season is over, so sharing can no longer be switched on. You can still withdraw.".to_string(),
            Refusal::Busy(Some(seconds)) => format!("Too many ranking requests in a short time. Try again in {} seconds.", seconds.max(&1)),
            Refusal::Busy(None) => "Too many ranking requests in a short time. Try again in a minute.".to_string(),
            Refusal::Unavailable => "Rankings are temporarily unavailable. Nothing is lost; try again in a moment.".to_string(),
            Refusal::SignedOut => "Your session has ended. Sign in again.".to_string(),
            Refusal::Paused(text) => (*text).to_string(),
            Refusal::Unreachable => "No answer came back from the server. Check your connection and try again.".to_string(),
            Refusal::Other(message) => message.clone(),
        }
    }

    /// After this refusal nothing read earlier may stay on screen (names
    /// on a board are other players' and may have been withdrawn since).
    pub fn clears_names(&self) -> bool {
        matches!(self, Refusal::Unavailable | Refusal::SignedOut)
    }
}

/// Sort a failed request (pure).
pub fn refusal_from(code: Option<&str>, status: Option<u16>, retry_after: Option<u64>, message: &str) -> Refusal {
    match (code, status) {
        (Some("INVALID_RANKING_INPUT"), _) => Refusal::Invalid,
        (Some("SEASON_NOT_FOUND"), _) => Refusal::SeasonNotFound,
        (Some("PUBLIC_PROFILE_REQUIRED"), _) => Refusal::PublicProfileRequired,
        (Some("SEASON_CLOSED"), _) => Refusal::SeasonClosed,
        (Some("RATE_LIMIT_EXCEEDED"), _) | (_, Some(429)) => Refusal::Busy(retry_after),
        (_, Some(401)) => Refusal::SignedOut,
        (Some(code), _) if crate::services::status_service::explain(code).is_some() => {
            Refusal::Paused(crate::services::status_service::explain(code).unwrap_or_default())
        }
        (_, Some(503)) => Refusal::Unavailable,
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

fn unreadable() -> Refusal {
    Refusal::Other("The server sent an answer this app could not read.".to_string())
}

/// The query of a board or standing read. The season is omitted for "the
/// current one"; the ladder is always sent.
pub fn query(season: Option<&str>, ladder: Ladder, page: Option<(u32, u32)>) -> String {
    let mut parts = Vec::new();
    if let Some(season) = season.filter(|season| is_season_id(season)) {
        parts.push(format!("season={}", season));
    }
    parts.push(format!("ladder={}", ladder.wire()));
    if let Some((limit, offset)) = page {
        parts.push(format!("limit={}", limit.clamp(1, 50)));
        parts.push(format!("offset={}", offset));
    }
    format!("?{}", parts.join("&"))
}

/// `YYYY-Q1` to `YYYY-Q4`: the only thing ever put in a query as a season.
pub fn is_season_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 7 && bytes[..4].iter().all(u8::is_ascii_digit) && &bytes[4..6] == b"-Q" && (b'1'..=b'4').contains(&bytes[6])
}

pub async fn catalog() -> Result<Catalog, Refusal> {
    let value = api::get::<Value>("/api/rankings/seasons", Auth::Bearer).await.map_err(|error| refusal(&error))?;
    Catalog::parse(&value).ok_or_else(unreadable)
}

pub async fn board(season: Option<&str>, ladder: Ladder, limit: u32, offset: u32) -> Result<Board, Refusal> {
    let path = format!("/api/rankings{}", query(season, ladder, Some((limit, offset))));
    let value = api::get::<Value>(&path, Auth::Bearer).await.map_err(|error| refusal(&error))?;
    Board::parse(&value).ok_or_else(unreadable)
}

pub async fn standing(season: Option<&str>, ladder: Ladder) -> Result<Standing, Refusal> {
    let path = format!("/api/rankings/me{}", query(season, ladder, None));
    let value = api::get::<Value>(&path, Auth::Bearer).await.map_err(|error| refusal(&error))?;
    Standing::parse(&value).ok_or_else(unreadable)
}

/// Share (`true`) or withdraw (`false`) both ladders of `season`. Only ever
/// called after the player confirmed it. Answers the saved choice.
pub async fn set_visibility(season: &str, visible: bool) -> Result<bool, Refusal> {
    let body = json!({ "season": season, "visible": visible });
    let value = api::post::<Value, Value>("/api/rankings/visibility", &body, Auth::Bearer).await.map_err(|error| refusal(&error))?;
    value.get("visible").and_then(Value::as_bool).ok_or_else(unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn season() -> Value {
        json!({"id": "2026-Q4", "startsAt": 1_790_812_800_000_i64, "scoringStartsAt": 1_798_650_072_136_i64, "endsAt": 1_798_761_600_000_i64, "locksAt": 1_798_934_400_000_i64, "state": "active"})
    }

    #[test]
    fn reads_the_catalog_with_its_rules_and_tiers() {
        let catalog = Catalog::parse(&json!({"serverTime": 5, "seasons": [season(), {"id": "2026-Q3", "startsAt": 1, "endsAt": 2, "locksAt": 3, "state": "settling"}, {"id": "2026-Q2", "startsAt": 0, "endsAt": 1, "state": "final"}],
            "rules": {"version": 1, "baseline": 1000, "requiredOpponents": 3, "cash": {"required": 10, "prior": 20, "capBB": 20}, "tournament": {"required": 3, "prior": 3},
            "tiers": [{"name": "bronze", "minimum": 800}, {"name": "silver", "minimum": 975}, {"name": "mythic", "minimum": 1100}]}})).expect("catalog");
        assert_eq!(catalog.seasons.len(), 3);
        assert!(catalog.seasons[0].is_active());
        assert_eq!(catalog.seasons[0].label(), "2026 Q4");
        assert_eq!(catalog.seasons[1].state, SeasonState::Settling);
        assert_eq!(catalog.seasons[2].state, SeasonState::Closed("final".to_string()));
        assert_eq!(catalog.seasons[2].state_text(), "Final");
        assert_eq!(catalog.rules.cash, LadderRules { required: 10, prior: 20, cap_bb: Some(20) });
        assert_eq!(catalog.rules.tournament, LadderRules { required: 3, prior: 3, cap_bb: None });
        // Tier names and floors are whatever the catalog says.
        assert_eq!(catalog.rules.tiers.iter().map(|tier| (tier.label(), tier.minimum)).collect::<Vec<_>>(), vec![("Bronze".to_string(), 800), ("Silver".to_string(), 975), ("Mythic".to_string(), 1100)]);
        assert_eq!(catalog.rules.requirement(Ladder::Cash), "10 hands against at least 3 different opponents");
        assert_eq!(catalog.rules.requirement(Ladder::Tournament), "3 completed tournaments against at least 3 different opponents");
    }

    #[test]
    fn a_board_keeps_the_servers_order_and_ranks() {
        let board = Board::parse(&json!({"season": season(), "ladder": "cash", "entries": [
            {"playerId": "b", "displayName": "Bee", "games": 12, "rating": 1030, "tier": "platinum", "rank": 1},
            {"playerId": "a", "displayName": "Ay", "games": 30, "rating": 1030, "tier": "platinum", "rank": 1},
            {"playerId": "c", "displayName": "Sea", "games": 11, "rating": 990, "tier": "silver", "rank": 3}],
            "pagination": {"total": 23, "limit": 3, "offset": 0, "nextOffset": 3}})).expect("board");
        assert_eq!(board.entries.iter().map(|entry| (entry.player_id.as_str(), entry.rank)).collect::<Vec<_>>(), vec![("b", 1), ("a", 1), ("c", 3)]);
        assert_eq!((board.total, board.limit, board.offset, board.next_offset), (23, 3, 0, Some(3)));
        let empty = Board::parse(&json!({"season": season(), "ladder": "tournament", "entries": [], "pagination": {"total": 0, "limit": 20, "offset": 0, "nextOffset": null}})).expect("board");
        assert_eq!((empty.ladder, empty.next_offset), (Ladder::Tournament, None));
    }

    fn standing(over: Value) -> Standing {
        let mut value = json!({"season": season(), "ladder": "cash", "rating": 1000, "tier": null, "games": 0, "qualified": false, "remainingGames": 10, "remainingOpponents": 3,
            "recentRatings": [], "rank": null, "optedIn": false, "publicProfile": false, "finalRank": null, "champion": false});
        for (key, member) in over.as_object().expect("object") {
            value[key] = member.clone();
        }
        Standing::parse(&value).expect("standing")
    }

    #[test]
    fn my_standing_keeps_choice_profile_and_qualification_apart() {
        let fresh = standing(json!({}));
        assert_eq!(fresh.tier, None);
        assert_eq!(fresh.remaining_text().as_deref(), Some("To qualify you still need 10 more hands and 3 more different opponents."));
        assert_eq!(fresh.sharing_text(), "Private. Only you can see this standing.");
        let nearly = standing(json!({"remainingGames": 1, "remainingOpponents": 0, "games": 9}));
        assert_eq!(nearly.remaining_text().as_deref(), Some("To qualify you still need 1 more hand."));
        let opponents = standing(json!({"remainingGames": 0, "remainingOpponents": 1, "ladder": "tournament"}));
        assert_eq!(opponents.remaining_text().as_deref(), Some("To qualify you still need 1 more different opponent."));
        // Qualified privately.
        let private = standing(json!({"qualified": true, "remainingGames": 0, "remainingOpponents": 0, "tier": "silver", "rating": 998, "recentRatings": [1000, 999, 998]}));
        assert_eq!(private.remaining_text(), None);
        assert_eq!(private.recent_ratings, vec![1000, 999, 998]);
        assert!(private.sharing_text().starts_with("Private"));
        // Opted in, but the profile went private.
        assert!(standing(json!({"optedIn": true, "qualified": true})).sharing_text().contains("profile is private"));
        assert!(standing(json!({"optedIn": true, "publicProfile": true})).sharing_text().contains("once you qualify"));
        assert_eq!(standing(json!({"optedIn": true, "publicProfile": true, "qualified": true, "rank": 2})).sharing_text(), "Shared. Your place on the board is 2nd.");
        let ended = standing(json!({"finalRank": 1, "champion": true}));
        assert_eq!((ended.final_rank, ended.champion, ended.rank), (Some(1), true, None));
    }

    #[test]
    fn ordinals() {
        assert_eq!([1, 2, 3, 4, 11, 12, 13, 21, 22, 103, 111].map(ordinal).join(" "), "1st 2nd 3rd 4th 11th 12th 13th 21st 22nd 103rd 111th");
    }

    #[test]
    fn the_query_holds_only_known_members() {
        assert_eq!(query(None, Ladder::Cash, None), "?ladder=cash");
        assert_eq!(query(Some("2026-Q4"), Ladder::Tournament, Some((20, 40))), "?season=2026-Q4&ladder=tournament&limit=20&offset=40");
        assert_eq!(query(Some("2026-Q4&x=1"), Ladder::Cash, Some((500, 0))), "?ladder=cash&limit=50&offset=0");
        assert!(is_season_id("2027-Q1") && !is_season_id("2027-Q5") && !is_season_id("27-Q1") && !is_season_id("2027-q1"));
    }

    #[test]
    fn every_documented_error_is_sorted() {
        assert_eq!(refusal_from(Some("INVALID_RANKING_INPUT"), Some(400), None, "x"), Refusal::Invalid);
        assert_eq!(refusal_from(Some("SEASON_NOT_FOUND"), Some(404), None, "x"), Refusal::SeasonNotFound);
        assert_eq!(refusal_from(Some("PUBLIC_PROFILE_REQUIRED"), Some(409), None, "x"), Refusal::PublicProfileRequired);
        assert_eq!(refusal_from(Some("SEASON_CLOSED"), Some(409), None, "x"), Refusal::SeasonClosed);
        assert_eq!(refusal_from(Some("RATE_LIMIT_EXCEEDED"), Some(429), Some(12), "x"), Refusal::Busy(Some(12)));
        assert_eq!(refusal_from(Some("401"), Some(401), None, "x"), Refusal::SignedOut);
        assert_eq!(refusal_from(None, Some(503), None, "x"), Refusal::Unavailable);
        assert_eq!(refusal_from(Some("SERVICE_UNAVAILABLE"), Some(503), None, "x"), Refusal::Unavailable);
        assert!(matches!(refusal_from(Some("MAINTENANCE"), Some(503), None, "x"), Refusal::Paused(_)));
        assert_eq!(refusal_from(None, None, None, "x"), Refusal::Unreachable);
        assert!(Refusal::Unavailable.clears_names() && !Refusal::Busy(None).clears_names());
        assert!(Refusal::PublicProfileRequired.text().contains("does not change it"));
        assert!(Refusal::SeasonClosed.text().contains("still withdraw"));
    }
}
