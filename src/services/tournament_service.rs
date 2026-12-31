//! Tournaments (`/api/tournaments`): types and every REST call.
//!
//! One `Tournament` object describes an event everywhere: the list rows, the
//! detail read, the answer to every registration action, the `tournament`
//! field of a table state and the `tournament_complete` socket frame. A
//! tournament's table id is its own id, so its table page is `/game/<id>`.
//!
//! Entrants are player ids only; `resolve_names` finds names where the server
//! exposes them (table seats once running, public profiles, friends).
use std::cell::RefCell;
use std::collections::HashMap;

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::services::auth_service;
use crate::types::PokerError;

// Limits from the backend's integration guide; the server answers a bare
// 400 "Invalid tournament settings", so the client checks them itself.
pub const MIN_BUY_IN: i64 = 10;
pub const MAX_BUY_IN: i64 = 50_000;
pub const MIN_ENTRANTS: u32 = 2;
pub const MAX_ENTRANTS: u32 = 36;
pub const MIN_SEATS_PER_TABLE: u32 = 3;
pub const MAX_SEATS_PER_TABLE: u32 = 9;
pub const MAX_TABLES: u32 = 4;
pub const MIN_BIG_BLIND: i64 = 2;
pub const MAX_HANDS_PER_LEVEL: u32 = 100;
pub const MIN_CLOCK_SECONDS: u32 = 5;
pub const MAX_CLOCK_SECONDS: u32 = 120;
pub const MAX_SCHEDULE_DAYS: u32 = 30;
/// An event that has not started expires (and refunds) after this long.
pub const UNSTARTED_EXPIRY_MINUTES: u32 = 30;
/// The largest `limit` the listing accepts (51 and up is a 400).
pub const MAX_PAGE_SIZE: u32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TournamentStatus {
    #[default]
    Registering,
    Running,
    /// Play is over and prizes are being paid.
    Settling,
    Completed,
    Cancelled,
    #[serde(other)]
    Unknown,
}

impl TournamentStatus {
    /// The value of the list endpoint's `status` query parameter.
    pub fn wire(self) -> &'static str {
        match self {
            TournamentStatus::Registering => "registering",
            TournamentStatus::Running => "running",
            TournamentStatus::Settling => "settling",
            TournamentStatus::Completed => "completed",
            TournamentStatus::Cancelled => "cancelled",
            TournamentStatus::Unknown => "",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TournamentStatus::Registering => "Registering",
            TournamentStatus::Running => "Running",
            TournamentStatus::Settling => "Paying prizes",
            TournamentStatus::Completed => "Completed",
            TournamentStatus::Cancelled => "Cancelled",
            TournamentStatus::Unknown => "Unknown",
        }
    }

    /// Cards are being dealt, or prizes are being paid out.
    pub fn in_play(self) -> bool {
        matches!(self, TournamentStatus::Running | TournamentStatus::Settling)
    }

    pub fn is_over(self) -> bool {
        matches!(self, TournamentStatus::Completed | TournamentStatus::Cancelled)
    }
}

/// One table of a running tournament.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct TournamentTable {
    /// Starts at one; read its state with `GET /api/tables/{id}?table=N`.
    pub table_number: u32,
    pub player_ids: Vec<String>,
    pub game_id: Option<String>,
}

/// Where a player finished and what they were paid.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Finish {
    pub player_id: String,
    pub place: u32,
    pub prize: i64,
    /// Absent on events that finished before the server recorded names.
    pub username: Option<String>,
}

/// `{id, username}` as sent in `entrantDetails` and `waitlistDetails`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayerName {
    pub id: String,
    pub username: String,
    /// The club the entrant plays for, in a community competition.
    pub team_id: Option<String>,
}

/// One club's line in a community competition (`standings`). Points are for
/// finishing places and have no chip value; they stay 0 until the result.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamStanding {
    pub club_id: String,
    pub entrants: i64,
    pub points: i64,
    pub prizes: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Tournament {
    pub id: String,
    /// Same as `id`: the table page for the event is `/game/<id>`.
    pub table_id: String,
    pub name: String,
    pub status: TournamentStatus,
    pub creator_id: String,
    /// The organiser's username. Absent on events from an older server.
    pub creator_username: Option<String>,
    /// The private club the event belongs to. Club events are readable by
    /// active members only (anyone else gets 404) and are left out of the
    /// public list.
    pub club_id: Option<String>,
    /// Set for a club competition opened from a community game (same value
    /// as `id`). Readable by the clubs' members only; not in any list.
    #[serde(default)]
    pub community_id: Option<String>,
    /// The clubs' lines of a community competition.
    #[serde(default)]
    pub standings: Vec<TeamStanding>,
    /// The league season this club game belongs to (a game the season's
    /// schedule opened). Absent for any other tournament.
    #[serde(default)]
    pub season_id: Option<String>,
    /// `canManage`: the reader may manage registration. Sent with the event,
    /// its registrations and the club lobby row; false for anyone else and
    /// in the public list. Absent from servers before release 5B.1.
    #[serde(default, rename = "canManage")]
    pub can_manage_flag: Option<bool>,
    /// `texas_holdem` or `omaha`.
    pub game_type: String,
    /// `no_limit` or `pot_limit`.
    pub betting_structure: String,
    pub buy_in: i64,
    pub max_players: u32,
    pub registered: u32,
    /// Player ids, in registration order.
    pub entrants: Vec<String>,
    /// Names for `entrants`. Empty on older events: use `display_name`,
    /// which falls back to the name cache and then to a short id.
    pub entrant_details: Vec<PlayerName>,
    pub min_players: u32,
    pub seats_per_table: u32,
    /// Scheduled start (ms since the epoch); `None` for an on-demand event,
    /// which starts when full or when its creator starts it.
    pub starts_at: Option<f64>,
    /// The creator has paused new registrations and waitlist promotions.
    pub paused: bool,
    /// A direct seat is available.
    pub registration_open: bool,
    /// A full scheduled event still takes names for its queue. `None` from
    /// a server that does not say: see `takes_waitlist`.
    pub waitlist_open: Option<bool>,
    /// How many players are queued for a place.
    pub waitlisted: u32,
    pub prize_pool: i64,
    pub prize_percentages: Vec<f64>,
    /// Chips per place with the current field, first place first.
    pub prizes: Vec<i64>,
    pub finishes: Vec<Finish>,
    pub tables: Vec<TournamentTable>,
    pub created_at: f64,
    /// When registration ends (ms): the scheduled start, or the expiry of an
    /// on-demand event that never started.
    pub registration_closes_at: Option<f64>,
    pub finished_at: Option<f64>,
    pub level: u32,
    pub hands_per_level: u32,
    pub big_blind: i64,
    pub small_blind: i64,
    /// Rounds dealt so far.
    pub hand_number: u32,
    pub eliminated: Vec<String>,
    pub winner_id: Option<String>,
    pub revision: u64,
    pub updated_at: f64,
    // Only on `GET /{id}/registrations`:
    /// The signed-in player is an entrant.
    pub registered_me: bool,
    /// One-based place in the queue; zero when not queued.
    pub waitlist_position: u32,
    /// Queued player ids, sent to the creator only.
    pub waitlist: Option<Vec<String>>,
    /// Names for `waitlist`, in the same order (creator only).
    pub waitlist_details: Option<Vec<PlayerName>>,
}

impl Tournament {
    /// Put every name this snapshot carries into the name cache, so
    /// `display_name` / `known_name` answer for its players on any page.
    fn remember_names(self) -> Self {
        if let Some(username) = &self.creator_username {
            remember_name(&self.creator_id, username);
        }
        for player in self.entrant_details.iter().chain(self.waitlist_details.iter().flatten()) {
            remember_name(&player.id, &player.username);
        }
        for finish in &self.finishes {
            if let Some(username) = &finish.username {
                remember_name(&finish.player_id, username);
            }
        }
        self
    }

    pub fn is_scheduled(&self) -> bool {
        self.starts_at.is_some()
    }

    /// The waiting list is open to new names. The server says so with
    /// `waitlistOpen`; one that does not is taken to queue for any full
    /// scheduled event that is not paused.
    pub fn takes_waitlist(&self) -> bool {
        self.waitlist_open
            .unwrap_or_else(|| self.is_full() && self.is_scheduled() && !self.paused)
    }

    pub fn is_full(&self) -> bool {
        self.registered >= self.max_players
    }

    /// A ticket covers one entry to a public tournament with a 100-chip
    /// buy-in. Club and community events take chips only (the server
    /// refuses a ticket there with `TICKET_INELIGIBLE`).
    pub fn takes_ticket(&self) -> bool {
        self.buy_in == TICKET_BUY_IN && self.club_id.is_none() && self.community_id.is_none() && self.season_id.is_none()
    }

    /// The club an entrant plays for in a community competition.
    pub fn team_of(&self, player_id: &str) -> Option<&str> {
        self.entrant_details.iter().find(|player| player.id == player_id).and_then(|player| player.team_id.as_deref())
    }

    pub fn is_entrant(&self, player_id: &str) -> bool {
        self.entrants.iter().any(|id| id == player_id)
    }

    pub fn is_creator(&self, player_id: &str) -> bool {
        !player_id.is_empty() && self.creator_id == player_id
    }

    /// The signed-in player may manage registration (pause, remove, start,
    /// cancel): the creator, and for a club event every manager of the club.
    /// The server says so with `canManage`. Only a server that does not send
    /// the field is second-guessed: the creator, or a club event whose
    /// `/registrations` came with the queue (`waitlist`).
    pub fn can_manage(&self, player_id: &str) -> bool {
        self.can_manage_flag.unwrap_or_else(|| {
            self.is_creator(player_id) || (self.club_id.is_some() && self.waitlist.is_some())
        })
    }

    /// The creator may start it now: on-demand, registering, minimum met.
    pub fn can_start(&self) -> bool {
        self.status == TournamentStatus::Registering
            && !self.is_scheduled()
            && self.registered >= self.min_players.max(2)
    }

    /// The table a player is assigned to while the event runs.
    pub fn table_of(&self, player_id: &str) -> Option<u32> {
        self.tables
            .iter()
            .find(|table| table.player_ids.iter().any(|id| id == player_id))
            .map(|table| table.table_number)
    }

    /// Still in: an entrant who has not been eliminated.
    pub fn players_left(&self) -> usize {
        self.entrants
            .iter()
            .filter(|id| !self.eliminated.contains(id))
            .count()
    }

    pub fn game_name(&self) -> &'static str {
        match self.game_type.as_str() {
            "omaha" => "Omaha",
            "omaha_hi_lo" => "Omaha Hi-Lo",
            "7_card_stud" | "seven_card_stud" => "Seven Card Stud",
            _ => "Texas Hold'em",
        }
    }

    pub fn betting_name(&self) -> &'static str {
        match self.betting_structure.as_str() {
            "pot_limit" => "Pot-limit",
            "limit" | "fixed_limit" => "Fixed-limit",
            _ => "No-limit",
        }
    }
}

/// Settings for `POST /api/tournaments`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewTournament {
    pub name: String,
    pub buy_in: i64,
    pub max_players: u32,
    pub seats_per_table: u32,
    pub min_players: u32,
    /// Positive whole percentages, descending, totalling 100.
    pub prize_percentages: Vec<u32>,
    pub game_type: String,
    pub betting_structure: String,
    pub big_blind: i64,
    pub hands_per_level: u32,
    /// Seconds a player has to act.
    pub time_bank: u32,
    /// ISO 8601 with a UTC offset or `Z`; `None` for an on-demand event.
    pub starts_at: Option<String>,
    /// Host the event in this club (managers and owners): members only.
    pub club_id: Option<String>,
}

/// What a server before release 5B.1 answers (403) when a club game cannot
/// be created, for both causes at once.
const CLUB_HOSTING_REFUSED: &str = "Club hosting permission required or game limit reached";
/// Open tables and tournaments a club may have at once.
pub const CLUB_MAX_OPEN_ROOMS: u32 = 20;

/// The plain text for a refused club game, from `error.code`:
/// `CLUB_FORBIDDEN` (403, not a manager or owner), `CLUB_GAME_LIMIT` (409,
/// 20 open rooms) and `CLUB_PASSWORD_UNSUPPORTED` (400). `None` for any
/// other refusal.
pub fn club_hosting_refusal(code: Option<&str>, message: &str) -> Option<String> {
    match code {
        Some("CLUB_FORBIDDEN") => Some("Not created. Only a manager or the owner of this club can open its games, and you are no longer one.".to_string()),
        Some("CLUB_GAME_LIMIT") => Some(format!(
            "Not created. The club already has its {} open tables and tournaments. Close an empty table or wait for a tournament to finish, then try again.",
            CLUB_MAX_OPEN_ROOMS
        )),
        Some("CLUB_PASSWORD_UNSUPPORTED") => Some("Not created. Club games are for members and cannot have a password.".to_string()),
        // A server that does not tell the causes apart.
        _ if message.contains(CLUB_HOSTING_REFUSED) => Some(format!(
            "Not created. Either you are no longer a manager or owner of this club, or the club already has its {} open tables and tournaments. Close an empty table or wait for a tournament to finish, then try again.",
            CLUB_MAX_OPEN_ROOMS
        )),
        _ => None,
    }
}

/// What anyone but the organiser is told when they try to manage a public
/// tournament (`403 TOURNAMENT_FORBIDDEN`).
pub const ORGANISER_ONLY: &str = "Only the organiser can do that.";

/// What a club member who is not a manager is told when they try to manage
/// a club event (`403 CLUB_FORBIDDEN`).
pub const CLUB_MANAGER_ONLY: &str = "Only a manager or the owner of the club can do that.";

/// The buy-in a tournament ticket covers.
pub const TICKET_BUY_IN: i64 = 100;
/// 409 `TEAM_FULL`: a competition between two clubs gives each half the field.
pub const TEAM_FULL_TEXT: &str = "Your club's places in this competition are all taken. Nothing was taken from your bankroll.";
/// 400 `INVALID_ENTRY`.
pub const INVALID_ENTRY_TEXT: &str = "The entry was not accepted as sent. Refresh the page and try again. Nothing was charged.";
/// A ticket registration that got no answer.
pub const TICKET_UNCLEAR_TEXT: &str = "The server did not answer, so it is not known whether the ticket entry went through. The tournament and your tickets were read again: check above whether you are registered before you try again. Nothing is sent again by itself, and chips are never used in place of the ticket.";

/// The sentence for a refusal that has one, by its code or (for the one
/// uncoded wallet refusal) its message.
pub fn entry_refusal(code: Option<&str>, message: &str) -> Option<String> {
    use crate::services::economy_service as economy;
    match (code, message) {
        (Some("TICKET_INELIGIBLE"), _) => Some(economy::TICKET_INELIGIBLE_TEXT.to_string()),
        (Some("STORE_PAUSED"), _) => Some(economy::STORE_PAUSED_TEXT.to_string()),
        (Some("TEAM_FULL"), _) => Some(TEAM_FULL_TEXT.to_string()),
        (Some("INVALID_ENTRY"), _) => Some(INVALID_ENTRY_TEXT.to_string()),
        (_, "Ticket unavailable") | (_, "Ticket requires a matching tournament") => Some(economy::TICKET_UNAVAILABLE_TEXT.to_string()),
        _ => None,
    }
}

/// True for one of the entry sentences above (the page has advice for it).
pub fn is_entry_text(text: &str) -> bool {
    use crate::services::economy_service as economy;
    [economy::TICKET_INELIGIBLE_TEXT, economy::STORE_PAUSED_TEXT, economy::TICKET_UNAVAILABLE_TEXT, TEAM_FULL_TEXT, INVALID_ENTRY_TEXT, TICKET_UNCLEAR_TEXT].contains(&text)
}

/// The message of a failed tournament action, with the coded refusals that
/// have their own wording already put in the player's terms.
pub fn action_error_text(error: PokerError) -> String {
    match api::error_code(&error).as_deref() {
        Some("CLUB_FORBIDDEN") => CLUB_MANAGER_ONLY.to_string(),
        Some("TOURNAMENT_FORBIDDEN") => ORGANISER_ONLY.to_string(),
        code => {
            let raw = match &error {
                PokerError::GameError(message) => message.clone(),
                _ => String::new(),
            };
            entry_refusal(code, &raw).unwrap_or_else(|| error_text(error))
        }
    }
}

/// One page of the public list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TournamentPage {
    pub tournaments: Vec<Tournament>,
    pub has_more: bool,
    pub next_offset: Option<u32>,
}

fn path(id: &str, suffix: &str) -> String {
    format!("/api/tournaments/{}{}", id, suffix)
}

/// `GET /api/tournaments?status=&limit=&offset=` (public). `None` lists every state.
pub async fn list_tournaments(
    status: Option<TournamentStatus>,
    limit: u32,
    offset: u32,
) -> Result<TournamentPage, PokerError> {
    let limit = limit.clamp(1, MAX_PAGE_SIZE);
    let mut url = format!("/api/tournaments?limit={}&offset={}", limit, offset);
    if let Some(status) = status {
        url.push_str(&format!("&status={}", status.wire()));
    }
    let data: Value = api::get(&url, Auth::None).await?;
    let tournaments = data
        .get("tournaments")
        .cloned()
        .map(serde_json::from_value::<Vec<Tournament>>)
        .transpose()?
        .unwrap_or_default()
        .into_iter()
        .map(Tournament::remember_names)
        .collect();
    let pagination = data.get("pagination");
    Ok(TournamentPage {
        tournaments,
        has_more: pagination
            .and_then(|p| p.get("hasMore"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        next_offset: pagination
            .and_then(|p| p.get("nextOffset"))
            .and_then(Value::as_u64)
            .map(|offset| offset as u32),
    })
}

/// `GET /api/tournaments/{id}`. Public for public events; a club event
/// answers its members only, so the token is sent whenever there is one.
pub async fn fetch_tournament(id: &str) -> Result<Tournament, PokerError> {
    let auth = if api::access_token().is_some() { Auth::Bearer } else { Auth::None };
    api::get::<Tournament>(&path(id, ""), auth)
        .await
        .map(Tournament::remember_names)
}

/// `GET /api/tournaments/{id}/registrations`: the tournament plus
/// `registered_me`, `waitlist_position` and, for the creator, `waitlist`.
pub async fn fetch_registrations(id: &str) -> Result<Tournament, PokerError> {
    api::get::<Tournament>(&path(id, "/registrations"), Auth::Bearer)
        .await
        .map(Tournament::remember_names)
}

/// `POST /api/tournaments`. The creator is not registered by this.
pub async fn create_tournament(settings: &NewTournament) -> Result<Tournament, PokerError> {
    let mut body = json!({
        "name": settings.name.trim(),
        "buyIn": settings.buy_in,
        "maxPlayers": settings.max_players,
        "seatsPerTable": settings.seats_per_table,
        "minPlayers": settings.min_players,
        "prizePercentages": settings.prize_percentages,
        "gameType": settings.game_type,
        "bettingStructure": settings.betting_structure,
        "bigBlind": settings.big_blind,
        "handsPerLevel": settings.hands_per_level,
        "timeBank": settings.time_bank,
    });
    if let Some(starts_at) = &settings.starts_at {
        body["startsAt"] = json!(starts_at);
    }
    if let Some(club_id) = &settings.club_id {
        body["clubId"] = json!(club_id);
    }
    api::post::<Value, Tournament>("/api/tournaments", &body, Auth::Bearer)
        .await
        .map(Tournament::remember_names)
}

async fn action(id: &str, suffix: &str, body: Value) -> Result<Tournament, PokerError> {
    api::post::<Value, Tournament>(&path(id, suffix), &body, Auth::Bearer)
        .await
        .map(Tournament::remember_names)
}

/// Reserve the buy-in from the bankroll and take a place in the field.
pub async fn register(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/register", json!({})).await
}

/// Enter with a tournament ticket: `{"ticketId"}`. The ticket is held and
/// the player's available chips are not touched. A refusal never falls
/// back to chips, and nothing here sends it twice.
pub async fn register_with_ticket(id: &str, ticket_id: &str) -> Result<Tournament, PokerError> {
    action(id, "/register", ticket_body(ticket_id)).await
}

pub fn ticket_body(ticket_id: &str) -> Value {
    json!({ "ticketId": ticket_id })
}

/// Withdraw a registration or a place in the queue before the start.
pub async fn unregister(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/unregister", json!({})).await
}

/// Queue for a full scheduled event. The buy-in is taken automatically if a
/// place opens, so ask the player for consent first.
pub async fn join_waitlist(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/waitlist", json!({})).await
}

/// Creator: start an on-demand event that has reached its minimum.
pub async fn start(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/start", json!({})).await
}

/// Creator: stop new registrations and waitlist promotions.
pub async fn pause(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/pause", json!({})).await
}

pub async fn resume(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/resume", json!({})).await
}

/// Creator: remove an entrant or a queued player (their hold is released).
pub async fn remove_player(id: &str, player_id: &str) -> Result<Tournament, PokerError> {
    action(id, "/remove", json!({ "playerId": player_id })).await
}

/// Creator: cancel before play and refund the field.
pub async fn cancel(id: &str) -> Result<Tournament, PokerError> {
    action(id, "/cancel", json!({})).await
}

/// The message inside a backend error, without the error-kind prefix.
pub fn error_text(error: PokerError) -> String {
    if let Some(text) = crate::components::lobby::lobby_data::coded_refusal(&error) {
        return text;
    }
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message) => message,
        other => other.to_string(),
    }
}

/// The bankroll as `(available, reserved)`: the wallet balance includes
/// chips held for tournament entries and table stacks (`frozen`), which
/// cannot be spent again. `None` when the wallet could not be read.
/// `fresh` drops the cached wallet first (after chips have moved).
pub async fn bankroll(fresh: bool) -> Option<(i64, i64)> {
    if fresh {
        auth_service::forget_wallet();
    }
    let wallet = auth_service::fetch_wallet().await.ok()?;
    // The same figures the header and profile use.
    Some((wallet.spendable(), wallet.reserved()))
}

// ---------------------------------------------------------------------------
// Email preferences (`/api/account/notifications`)
// ---------------------------------------------------------------------------

pub use crate::services::support_service::EmailPreferences;

/// `GET /api/account/notifications`.
pub async fn notification_preferences() -> Result<EmailPreferences, PokerError> {
    crate::services::support_service::email_preferences().await
}

/// `POST /api/account/notifications`, changing only the tournament reminder.
/// The server wants both booleans, so `current` supplies the other one.
/// 409 "Verify your email first" when the address is not verified.
pub async fn set_tournament_reminders(
    current: EmailPreferences,
    on: bool,
) -> Result<EmailPreferences, PokerError> {
    crate::services::support_service::save_email_preferences(EmailPreferences { tournaments: on, ..current }).await
}

// ---------------------------------------------------------------------------
// Player names
// ---------------------------------------------------------------------------

thread_local! {
    /// Names found so far, by player id. `None`: looked up, nothing public.
    static NAMES: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
}

/// A name already known for a player, if any.
pub fn known_name(player_id: &str) -> Option<String> {
    NAMES.with(|names| names.borrow().get(player_id).cloned().flatten())
}

/// Record a name learned elsewhere (the signed-in player, a table seat, ...).
pub fn remember_name(player_id: &str, name: &str) {
    if !player_id.is_empty() && !name.trim().is_empty() {
        NAMES.with(|names| {
            names
                .borrow_mut()
                .insert(player_id.to_string(), Some(name.trim().to_string()))
        });
    }
}

/// What to call a player: their name when one is known, otherwise
/// "Player 1a2b3c4d" from the start of their id.
pub fn display_name(player_id: &str) -> String {
    known_name(player_id).unwrap_or_else(|| {
        let short: String = player_id.chars().take(8).collect();
        format!("Player {}", short)
    })
}

/// Find names for the given players, as far as the server allows:
/// the seats of the tournament's tables once it runs (`with_tables`), the
/// friends list, then each remaining player's public profile. Results are
/// cached for the page's lifetime, so repeated calls only ask about new ids.
/// Returns true when at least one new name was found.
pub async fn resolve_names(tournament: &Tournament, with_tables: bool) -> bool {
    let wanted: Vec<String> = tournament
        .entrants
        .iter()
        .chain(tournament.waitlist.iter().flatten())
        .chain(tournament.finishes.iter().map(|finish| &finish.player_id))
        // The organiser needs a lookup only when the event does not name them.
        .chain(tournament.creator_username.is_none().then_some(&tournament.creator_id))
        .filter(|id| !id.is_empty())
        .cloned()
        .collect();
    // Never looked up, as opposed to looked up without finding a name.
    let unknown = |id: &String| NAMES.with(|names| !names.borrow().contains_key(id));
    let unnamed = |id: &String| known_name(id).is_none();
    // Seats can name players whose profile is private, so tables are read
    // again while someone seated is still nameless.
    let seated_unnamed = with_tables
        && tournament
            .tables
            .iter()
            .flat_map(|table| table.player_ids.iter())
            .any(unnamed);
    if !wanted.iter().any(unknown) && !seated_unnamed {
        return false;
    }
    let before = NAMES.with(|names| names.borrow().values().flatten().count());

    // Seats carry usernames for everyone still in.
    if seated_unnamed {
        let numbers: Vec<u32> = tournament
            .tables
            .iter()
            .filter(|table| table.player_ids.iter().any(unnamed))
            .map(|table| table.table_number)
            .collect();
        let states = join_all(numbers.iter().map(|number| {
            let url = format!("/api/tables/{}?table={}", tournament.id, number);
            async move { api::get::<Value>(&url, Auth::None).await }
        }))
        .await;
        for state in states.into_iter().flatten() {
            for player in state.get("players").and_then(Value::as_array).into_iter().flatten() {
                if let (Some(id), Some(name)) = (
                    player.get("id").and_then(Value::as_str),
                    player.get("username").and_then(Value::as_str),
                ) {
                    remember_name(id, name);
                }
            }
        }
    }

    // Friends come with usernames.
    if wanted.iter().any(unknown) && api::access_token().is_some() {
        if let Ok(friends) = api::get::<Value>("/api/friends", Auth::Bearer).await {
            for friend in friends.get("friends").and_then(Value::as_array).into_iter().flatten() {
                if let (Some(id), Some(name)) = (
                    friend.get("userId").and_then(Value::as_str),
                    friend.get("username").and_then(Value::as_str),
                ) {
                    remember_name(id, name);
                }
            }
        }
    }

    // Public profiles, one request per player still unknown (asked once).
    let remaining: Vec<String> = wanted.into_iter().filter(unknown).collect();
    let mut asked: Vec<String> = Vec::new();
    for id in remaining {
        if !asked.contains(&id) {
            asked.push(id);
        }
    }
    let profiles = join_all(asked.iter().map(|id| {
        let url = format!("/api/profiles/{}", id);
        async move { api::get::<Value>(&url, Auth::Bearer).await }
    }))
    .await;
    for (id, profile) in asked.iter().zip(profiles) {
        let name = profile.ok().and_then(|profile| {
            profile
                .get("displayName")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .map(|name| name.trim().to_string())
        });
        NAMES.with(|names| names.borrow_mut().insert(id.clone(), name));
    }

    NAMES.with(|names| names.borrow().values().flatten().count()) > before
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(extra: serde_json::Value) -> Tournament {
        let mut value = json!({"id": "t", "creatorId": "host", "maxPlayers": 2, "registered": 2,
            "startsAt": 1.0, "registrationOpen": false});
        value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn waitlist_follows_the_server_flag() {
        assert!(event(json!({"waitlistOpen": true})).takes_waitlist());
        // Full field and full queue: the server says no although the event is full and scheduled.
        assert!(!event(json!({"waitlistOpen": false})).takes_waitlist());
    }

    #[test]
    fn waitlist_is_inferred_without_the_flag() {
        assert!(event(json!({})).takes_waitlist());
        assert!(!event(json!({"paused": true})).takes_waitlist());
        assert!(!event(json!({"registered": 1})).takes_waitlist());
        assert!(!event(json!({"startsAt": null})).takes_waitlist());
    }

    #[test]
    fn club_managers_manage_registration() {
        let club = json!({"clubId": "c1"});
        // A manager who did not create the event gets the queue from the server.
        let mut manager = club.clone();
        manager["waitlist"] = json!([]);
        assert!(event(manager).can_manage("someone"));
        assert!(!event(club).can_manage("someone"));
        // Outside a club only the creator manages, queue or not.
        assert!(!event(json!({"waitlist": []})).can_manage("someone"));
        assert!(event(json!({})).can_manage("host"));
    }

    #[test]
    fn can_manage_field_wins_over_the_inference() {
        assert!(event(json!({"clubId": "c1", "canManage": true})).can_manage("someone"));
        // A demoted manager: the queue may still be on screen, the field says no.
        assert!(!event(json!({"clubId": "c1", "canManage": false, "waitlist": []})).can_manage("someone"));
        assert!(!event(json!({"canManage": false})).can_manage("host"));
        assert_eq!(event(json!({})).can_manage_flag, None);
    }

    #[test]
    fn club_hosting_refusal_is_explained() {
        assert!(club_hosting_refusal(Some("403"), "Club hosting permission required or game limit reached").unwrap().contains("Either"));
        let forbidden = club_hosting_refusal(Some("CLUB_FORBIDDEN"), "Club owner or manager required").unwrap();
        assert!(forbidden.contains("no longer one") && !forbidden.contains("20"));
        let limit = club_hosting_refusal(Some("CLUB_GAME_LIMIT"), "Close an open club game first").unwrap();
        assert!(limit.contains("20 open") && !limit.contains("manager"));
        assert!(club_hosting_refusal(Some("CLUB_PASSWORD_UNSUPPORTED"), "x").unwrap().contains("password"));
        assert_eq!(club_hosting_refusal(None, "Invalid tournament settings"), None);
    }

    #[test]
    fn organiser_name_comes_from_the_event() {
        let named = event(json!({"creatorUsername": "pt_host"})).remember_names();
        assert_eq!(named.creator_username.as_deref(), Some("pt_host"));
        assert_eq!(known_name("host").as_deref(), Some("pt_host"));
        assert_eq!(event(json!({})).creator_username, None);
    }

    #[test]
    fn a_community_competition_carries_teams_and_takes_chips_only() {
        // As recorded from staging (a7df43d41f70) after the result.
        let done = event(json!({"communityId": "g", "id": "g", "status": "completed", "buyIn": 100,
            "standings": [{"clubId": "away", "entrants": 1, "points": 2, "prizes": 200}, {"clubId": "home", "entrants": 1, "points": 1, "prizes": 0}],
            "entrants": ["a", "b"],
            "entrantDetails": [{"id": "a", "username": "pt_a", "teamId": "home"}, {"id": "b", "username": "pt_b", "teamId": "away"}]}));
        assert_eq!(done.community_id.as_deref(), Some("g"));
        assert_eq!(done.standings.len(), 2);
        assert_eq!((done.standings[0].club_id.as_str(), done.standings[0].points, done.standings[0].prizes), ("away", 2, 200));
        assert_eq!((done.team_of("a"), done.team_of("b"), done.team_of("c")), (Some("home"), Some("away"), None));
        assert!(!done.takes_ticket(), "a community event never takes a ticket");
        // An ordinary event has neither.
        let public = event(json!({"id": "t", "buyIn": 100, "entrantDetails": [{"id": "a", "username": "pt_a"}]}));
        assert!(public.standings.is_empty() && public.community_id.is_none() && public.team_of("a").is_none());
    }

    #[test]
    fn a_ticket_is_for_a_public_100_chip_tournament_only() {
        assert!(event(json!({"buyIn": 100})).takes_ticket());
        assert!(!event(json!({"buyIn": 200})).takes_ticket());
        assert!(!event(json!({"buyIn": 50})).takes_ticket());
        assert!(!event(json!({"buyIn": 100, "clubId": "c"})).takes_ticket());
        assert!(!event(json!({"buyIn": 100, "clubId": "c", "seasonId": "s"})).takes_ticket());
        assert!(!event(json!({"buyIn": 100, "communityId": "g"})).takes_ticket());
        // The body names the ticket and nothing else; chips entry sends {}.
        assert_eq!(ticket_body("item-1"), json!({"ticketId": "item-1"}));
    }

    #[test]
    fn entry_refusals_have_their_own_sentences() {
        use crate::services::economy_service as economy;
        assert_eq!(entry_refusal(Some("TICKET_INELIGIBLE"), "Use a ticket at a public 100-chip tournament").as_deref(), Some(economy::TICKET_INELIGIBLE_TEXT));
        assert_eq!(entry_refusal(Some("STORE_PAUSED"), "x").as_deref(), Some(economy::STORE_PAUSED_TEXT));
        assert_eq!(entry_refusal(Some("TEAM_FULL"), "Team full").as_deref(), Some(TEAM_FULL_TEXT));
        assert_eq!(entry_refusal(Some("INVALID_ENTRY"), "Invalid tournament entry").as_deref(), Some(INVALID_ENTRY_TEXT));
        // The wallet's refusal of a ticket hold has no code of its own.
        assert_eq!(entry_refusal(None, "Ticket unavailable").as_deref(), Some(economy::TICKET_UNAVAILABLE_TEXT));
        assert_eq!(entry_refusal(Some("SOMETHING"), "Ticket unavailable").as_deref(), Some(economy::TICKET_UNAVAILABLE_TEXT));
        assert_eq!(entry_refusal(None, "Seat unavailable"), None);
        for text in [TEAM_FULL_TEXT, INVALID_ENTRY_TEXT, TICKET_UNCLEAR_TEXT, economy::TICKET_UNAVAILABLE_TEXT] {
            assert!(is_entry_text(text) && !text.contains('$'));
        }
        assert!(TICKET_UNCLEAR_TEXT.contains("never used in place of the ticket"));
        assert!(!is_entry_text("Seat unavailable"));
    }
}
