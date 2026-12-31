// Community games (Phase 8D): friend groups, home games and club
// competitions, under `/api/community`.
//
// * `GET ?offset=` is the player's dashboard: `groups` (a group whose
//   `accepted` is null is an invitation) and `games`, up to 50 of each per
//   page; `hasMore` asks for `offset + 50`. Pages are merged by id.
// * Groups: `POST /groups {name}`, `GET /groups/{id}` (roster, accepted
//   members only), `POST /groups/{id}/invite {playerIds, role}` (owner; 1–20
//   accepted friends, all or nothing), `/accept` `/decline` `/leave`
//   `/revoke` with `{ticket}`, `/archive {}`.
// * Home games: `POST /nights` (immediate without `schedule`, else up to 12
//   nights), `POST /games/{id}/move|cancel` with the game's `revision`,
//   `POST /games/{id}/open {}` at or after the start (the game id is then
//   the table id), the owner closes the empty table with
//   `POST /api/tables/{id}/close {}`.
// * Club competitions: `POST /competitions`, `/games/{id}/approve|decline`
//   by the other club, `/open` by the host; the game id is then the
//   tournament id of the ordinary tournament pages.
//
// Rules this module keeps:
// * A TICKET is a secret bound to one account and one invitation. It lives
//   in memory only: never in a URL, in storage, in a log or in an error
//   text. `Debug` of the types here prints `<ticket>` in its place.
// * Nothing here moves chips. Sitting down happens on the ordinary table
//   page, registering on the ordinary tournament page.
// * Refusals are read from `error.code` (`INVALID_COMMUNITY_INPUT` with
//   `error.field`, `COMMUNITY_FORBIDDEN`, `COMMUNITY_NOT_FOUND`,
//   `COMMUNITY_CONFLICT`). After a 409 the dashboard is read again before
//   anything is retried; nothing is retried by itself.
// * For the table page: `role_at(table_id)` says what the player may do at
//   a home game's table (from what this session last read; memory only,
//   dropped when the account changes) and `refresh_role(table_id)` asks
//   the server.
use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::services::league_service::{self as leagues, LocalTime};
use crate::types::PokerError;

const BASE: &str = "/api/community";
pub const PAGE_SIZE: usize = 50;
pub const NAME_MIN: usize = 3;
pub const NAME_MAX: usize = 50;
/// Friends invited in one request.
pub const INVITE_MAX: usize = 20;
/// People in a group, the owner and pending guests included.
pub const GROUP_MAX: usize = 50;
/// Active groups one player can own.
pub const OWNED_MAX: usize = 10;
/// Nights one request can schedule.
pub const NIGHTS_MAX: usize = 12;
/// How far ahead the first night may be (days).
pub const WINDOW_DAYS: i64 = 366;
/// `CustomEvent` on `window` (no detail): what `role_at` answers changed.
pub const ROLE_EVENT: &str = "primo-community-role";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// What a member of a group may do there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    /// Can sit down and play.
    Player,
    /// Can watch; cannot reserve or buy a seat.
    Viewer,
}

impl Role {
    pub fn from_wire(text: &str) -> Role {
        match text {
            "owner" => Role::Owner,
            "viewer" => Role::Viewer,
            _ => Role::Player,
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Player => "player",
            Role::Viewer => "viewer",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::Owner => "Owner",
            Role::Player => "Player",
            Role::Viewer => "Viewer (watch only)",
        }
    }

    /// Owners and players may take a seat; a viewer may only watch.
    pub fn can_sit(self) -> bool {
        self != Role::Viewer
    }
}

/// A ticket: shown to nobody, sent only in the body of the request it is for.
#[derive(Clone, PartialEq, Eq)]
pub struct Ticket(String);

impl Ticket {
    fn value(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<ticket>")
    }
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn optional(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    match value.get(key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn whole(value: &Value, key: &str) -> i64 {
    number(value, key).map(|number| number as i64).unwrap_or(0)
}

fn ticket(value: &Value) -> Option<Ticket> {
    optional(value, "ticket").map(Ticket)
}

fn unreadable() -> PokerError {
    PokerError::GameError("The server's answer could not be read.".to_string())
}

/// A friend group on the dashboard. `accepted` is `None` for an invitation
/// the player has not answered.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub owner_name: String,
    pub accepted: Option<f64>,
    pub role: Role,
    /// The player's own ticket for this group (answer, leave).
    pub ticket: Option<Ticket>,
}

impl Group {
    pub fn is_invitation(&self) -> bool {
        self.accepted.is_none()
    }

    fn from(value: &Value) -> Option<Group> {
        let id = optional(value, "id")?;
        Some(Group {
            id,
            name: text(value, "name"),
            owner: text(value, "owner"),
            owner_name: text(value, "ownerName"),
            accepted: number(value, "accepted").filter(|at| *at > 0.0),
            role: Role::from_wire(&text(value, "role")),
            ticket: ticket(value),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub player_id: String,
    pub username: String,
    /// `None`: invited, not answered yet (only the owner sees these).
    pub accepted: Option<f64>,
    pub role: Role,
    /// Only the owner sees other people's tickets (to revoke).
    pub ticket: Option<Ticket>,
}

/// `GET /groups/{id}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Roster {
    pub group: Group,
    pub members: Vec<Member>,
}

impl Roster {
    /// People counted against the group's size.
    pub fn size(&self) -> usize {
        self.members.len()
    }
}

pub fn roster_from(data: &Value) -> Option<Roster> {
    let group = Group::from(data)?;
    let members = data
        .get("members")
        .and_then(Value::as_array)
        .map(|members| {
            members
                .iter()
                .filter_map(|member| {
                    Some(Member {
                        player_id: optional(member, "playerId")?,
                        username: text(member, "username"),
                        accepted: number(member, "accepted").filter(|at| *at > 0.0),
                        role: Role::from_wire(&text(member, "role")),
                        ticket: ticket(member),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Roster { group, members })
}

/// What kind of event a game is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A group's cash game.
    HomeGame,
    /// A tournament inside one club.
    ClubCompetition,
    /// A tournament between two clubs.
    ClubChallenge,
}

/// The rules of a game, from `settings`. A home game has buy-in limits; a
/// competition has one buy-in and a field.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    pub name: String,
    pub game_type: String,
    pub betting_structure: String,
    pub max_players: i64,
    pub big_blind: i64,
    pub time_bank: i64,
    pub min_buy_in: i64,
    pub max_buy_in: i64,
    pub buy_in: i64,
    pub min_players: i64,
    pub prize_percentages: Vec<i64>,
}

impl Settings {
    fn from(value: &Value) -> Settings {
        Settings {
            name: text(value, "name"),
            game_type: text(value, "gameType"),
            betting_structure: text(value, "bettingStructure"),
            max_players: whole(value, "maxPlayers"),
            big_blind: whole(value, "bigBlind"),
            time_bank: whole(value, "timeBank"),
            min_buy_in: whole(value, "minBuyIn"),
            max_buy_in: whole(value, "maxBuyIn"),
            buy_in: whole(value, "buyIn"),
            min_players: whole(value, "minPlayers"),
            prize_percentages: value
                .get("prizePercentages")
                .and_then(Value::as_array)
                .map(|shares| shares.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default(),
        }
    }

    /// "No-limit Texas Hold'em".
    pub fn game_words(&self) -> String {
        let betting = match self.betting_structure.as_str() {
            "pot_limit" => "Pot-limit",
            _ => "No-limit",
        };
        let game = match self.game_type.as_str() {
            "omaha" => "Omaha",
            _ => "Texas Hold'em",
        };
        format!("{} {}", betting, game)
    }
}

/// The live part of an opened game. The table and tournament endpoints are
/// the authority; this is a hint for the list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    pub players: i64,
    pub spectators: i64,
    pub hand_number: i64,
    pub status: String,
    /// A team competition's result, once the server reports it.
    pub standings: Vec<TeamStanding>,
}

/// One club's line in a finished competition. Points have no chip value.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TeamStanding {
    pub team_id: String,
    pub entrants: i64,
    pub points: i64,
    pub prizes: i64,
    pub place: Option<i64>,
}

pub fn standings_from(value: &Value) -> Vec<TeamStanding> {
    value
        .get("standings")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(TeamStanding {
                        team_id: optional(row, "teamId").or_else(|| optional(row, "clubId")).or_else(|| optional(row, "id"))?,
                        entrants: number(row, "entrants").or_else(|| number(row, "entrantCount")).map(|n| n as i64).unwrap_or(0),
                        points: whole(row, "points"),
                        prizes: number(row, "prizes").or_else(|| number(row, "prize")).or_else(|| number(row, "totalPrizes")).map(|n| n as i64).unwrap_or(0),
                        place: number(row, "place").or_else(|| number(row, "rank")).map(|n| n as i64),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    pub id: String,
    pub series: String,
    pub organizer: String,
    /// The friend group of a home game.
    pub circle: Option<String>,
    /// The host club of a competition.
    pub home: Option<String>,
    /// The other club of a challenge.
    pub away: Option<String>,
    pub home_name: Option<String>,
    pub away_name: Option<String>,
    pub settings: Settings,
    /// UTC milliseconds.
    pub starts: f64,
    /// The IANA zone the game was scheduled in ("UTC" for an immediate game).
    pub zone: String,
    /// `proposed`, `scheduled`, `opening`, `open`, `closed`, `cancelled`.
    pub state: String,
    pub revision: i64,
    pub can_manage: bool,
    pub can_respond: bool,
    pub summary: Option<Summary>,
}

impl Game {
    fn from(value: &Value) -> Option<Game> {
        let id = optional(value, "id")?;
        let summary = value.get("summary").filter(|summary| summary.is_object()).map(|summary| Summary {
            players: whole(summary, "players"),
            spectators: whole(summary, "spectators"),
            hand_number: whole(summary, "handNumber"),
            status: text(summary, "status"),
            standings: standings_from(summary),
        });
        Some(Game {
            id,
            series: text(value, "series"),
            organizer: text(value, "organizer"),
            circle: optional(value, "circle"),
            home: optional(value, "home"),
            away: optional(value, "away"),
            home_name: optional(value, "homeName"),
            away_name: optional(value, "awayName"),
            settings: value.get("settings").map(Settings::from).unwrap_or_default(),
            starts: number(value, "starts").unwrap_or(0.0),
            zone: optional(value, "zone").unwrap_or_else(|| "UTC".to_string()),
            state: text(value, "state"),
            revision: whole(value, "revision"),
            can_manage: value.get("canManage").and_then(Value::as_bool).unwrap_or(false),
            can_respond: value.get("canRespond").and_then(Value::as_bool).unwrap_or(false),
            summary,
        })
    }

    pub fn kind(&self) -> Kind {
        match (&self.home, &self.away) {
            (Some(_), Some(_)) => Kind::ClubChallenge,
            (Some(_), None) => Kind::ClubCompetition,
            _ => Kind::HomeGame,
        }
    }

    pub fn is_over(&self) -> bool {
        matches!(self.state.as_str(), "closed" | "cancelled")
    }

    pub fn is_open(&self) -> bool {
        self.state == "open"
    }

    /// Scheduled (or interrupted while opening) and its start has come.
    pub fn can_open_now(&self, now_ms: f64) -> bool {
        matches!(self.state.as_str(), "scheduled" | "opening") && self.starts <= now_ms
    }

    /// A future night that has not been opened can be moved.
    pub fn can_move(&self, now_ms: f64) -> bool {
        self.can_manage && self.circle.is_some() && self.state == "scheduled" && self.starts > now_ms
    }

    /// An unopened game can be cancelled by whoever manages it.
    pub fn can_cancel(&self) -> bool {
        self.can_manage && matches!(self.state.as_str(), "scheduled" | "proposed")
    }

    pub fn state_label(&self, now_ms: f64) -> (&'static str, &'static str) {
        match self.state.as_str() {
            "proposed" => ("proposed", "Awaiting the other club"),
            "scheduled" if self.starts <= now_ms => ("ready", "Ready to open"),
            "scheduled" => ("scheduled", "Scheduled"),
            "opening" => ("ready", "Opening was interrupted"),
            "open" => ("open", "Open"),
            "closed" => ("closed", "Finished"),
            "cancelled" => ("cancelled", "Cancelled"),
            _ => ("scheduled", "Unknown"),
        }
    }

    /// "Fri 5 Mar 2027, 19:00 (America/New_York)" plus the viewer's own
    /// clock when that differs.
    pub fn when_words(&self, viewer_zone: &str) -> String {
        let there = leagues::zone_time(self.starts, &self.zone);
        let here = leagues::zone_time(self.starts, viewer_zone);
        when_words(there, &self.zone, here, viewer_zone)
    }
}

pub fn when_words(there: Option<LocalTime>, zone: &str, here: Option<LocalTime>, viewer_zone: &str) -> String {
    match (there, here) {
        (Some(there), Some(here)) if zone != viewer_zone && there != here => {
            format!("{} your time ({} in {})", here.words(), there.words(), zone)
        }
        (_, Some(here)) => format!("{} ({})", here.words(), viewer_zone),
        (Some(there), None) => format!("{} ({})", there.words(), zone),
        (None, None) => "at a time this browser cannot show".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dashboard {
    pub groups: Vec<Group>,
    pub games: Vec<Game>,
    pub offset: usize,
    pub has_more: bool,
}

pub fn dashboard_from(data: &Value) -> Dashboard {
    let list = |key: &str| data.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    Dashboard {
        groups: list("groups").iter().filter_map(Group::from).collect(),
        games: list("games").iter().filter_map(Game::from).collect(),
        offset: number(data, "offset").map(|offset| offset as usize).unwrap_or(0),
        has_more: data.get("hasMore").and_then(Value::as_bool).unwrap_or(false),
    }
}

impl Dashboard {
    /// Add a later page: rows are merged by id (a newer row replaces the
    /// one held), new ones are appended.
    pub fn merge(&mut self, page: Dashboard) {
        for group in page.groups {
            match self.groups.iter_mut().find(|held| held.id == group.id) {
                Some(held) => *held = group,
                None => self.groups.push(group),
            }
        }
        for game in page.games {
            match self.games.iter_mut().find(|held| held.id == game.id) {
                Some(held) => *held = game,
                None => self.games.push(game),
            }
        }
        self.offset = page.offset;
        self.has_more = page.has_more;
    }

    pub fn invitations(&self) -> Vec<&Group> {
        self.groups.iter().filter(|group| group.is_invitation()).collect()
    }

    pub fn my_groups(&self) -> Vec<&Group> {
        self.groups.iter().filter(|group| !group.is_invitation()).collect()
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn owned(&self, me: &str) -> usize {
        self.groups.iter().filter(|group| group.owner == me && !group.is_invitation()).count()
    }
}

// ---------------------------------------------------------------------------
// The player's role at a home game's table (for the table page)
// ---------------------------------------------------------------------------

/// What this session knows about roles: memory only, one account.
#[derive(Default)]
struct RoleBook {
    owner: String,
    /// Group id -> the player's role there (accepted memberships only).
    groups: HashMap<String, Role>,
    /// Game (= table) id -> its group.
    tables: HashMap<String, String>,
}

impl RoleBook {
    fn role_at(&self, table_id: &str) -> Option<Role> {
        self.groups.get(self.tables.get(table_id)?).copied()
    }

    /// Take in one dashboard page. A group is added, changed or (when it is
    /// only an invitation now) removed; games add their group.
    fn note(&mut self, page: &Dashboard) -> bool {
        let before = (self.groups.clone(), self.tables.len());
        for group in &page.groups {
            if group.is_invitation() {
                self.groups.remove(&group.id);
            } else {
                self.groups.insert(group.id.clone(), group.role);
            }
        }
        for game in &page.games {
            if let Some(circle) = &game.circle {
                self.tables.insert(game.id.clone(), circle.clone());
            }
        }
        before != (self.groups.clone(), self.tables.len())
    }

    /// A first page lists every group when it has no more: groups missing
    /// from it are gone (left, revoked, archived).
    fn replace_groups(&mut self, page: &Dashboard) {
        if page.offset == 0 && !page.has_more {
            self.groups.retain(|id, _| page.groups.iter().any(|group| &group.id == id && !group.is_invitation()));
        }
    }
}

thread_local! {
    static ROLES: RefCell<RoleBook> = RefCell::new(RoleBook::default());
}

fn player_id() -> String {
    api::session_get::<Value>(api::USER_KEY)
        .and_then(|user| user.get("id").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default()
}

/// Forget everything when another account is signed in.
fn check_owner() {
    let current = player_id();
    ROLES.with(|book| {
        let mut book = book.borrow_mut();
        if book.owner != current {
            *book = RoleBook { owner: current, ..RoleBook::default() };
        }
    });
}

fn note_page(page: &Dashboard) {
    check_owner();
    let changed = ROLES.with(|book| {
        let mut book = book.borrow_mut();
        let before = book.groups.len();
        book.replace_groups(page);
        let changed = book.note(page);
        changed || before != book.groups.len()
    });
    if changed {
        api::notify(ROLE_EVENT);
    }
}

/// What the player may do at the table of a home game, as last read in
/// this session: `Owner` and `Player` may sit, `Viewer` may only watch.
/// `None`: not known (nothing read yet, not a home game, or no longer a
/// member). Never a permission by itself: the server decides.
pub fn role_at(table_id: &str) -> Option<Role> {
    check_owner();
    ROLES.with(|book| book.borrow().role_at(table_id))
}

/// Ask the server for the player's role at a home game's table: one read
/// of the game, one of its group. `Ok(None)`: the game is not a group's
/// home game. An error with `COMMUNITY_NOT_FOUND` means no access (any
/// longer); what was known is then forgotten. Fires `ROLE_EVENT` when the
/// answer of `role_at` changed.
pub async fn refresh_role(table_id: &str) -> Result<Option<Role>, PokerError> {
    check_owner();
    let before = role_at(table_id);
    let forget = |table_id: &str| {
        let known = ROLES.with(|book| {
            let mut book = book.borrow_mut();
            match book.tables.get(table_id).cloned() {
                Some(circle) => book.groups.remove(&circle).is_some(),
                None => false,
            }
        });
        if known {
            api::notify(ROLE_EVENT);
        }
    };
    let found = match game(table_id).await {
        Ok(found) => found,
        Err(error) => {
            if api::error_code(&error).as_deref() == Some("COMMUNITY_NOT_FOUND") {
                forget(table_id);
            }
            return Err(error);
        }
    };
    let Some(circle) = found.circle.clone() else {
        return Ok(None);
    };
    let data: Result<Value, PokerError> = api::get(&format!("{}/groups/{}", BASE, circle), Auth::Bearer).await;
    let role = match data {
        Ok(data) => Role::from_wire(&text(&data, "role")),
        Err(error) => {
            if api::error_code(&error).as_deref() == Some("COMMUNITY_NOT_FOUND") {
                ROLES.with(|book| book.borrow_mut().tables.insert(table_id.to_string(), circle.clone()));
                forget(table_id);
            }
            return Err(error);
        }
    };
    ROLES.with(|book| {
        let mut book = book.borrow_mut();
        book.tables.insert(table_id.to_string(), circle.clone());
        book.groups.insert(circle, role);
    });
    if before != Some(role) {
        api::notify(ROLE_EVENT);
    }
    Ok(Some(role))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// One page of the dashboard.
pub async fn dashboard(offset: usize) -> Result<Dashboard, PokerError> {
    let data: Value = api::get(&format!("{}?offset={}", BASE, offset), Auth::Bearer).await?;
    let page = dashboard_from(&data);
    note_page(&page);
    Ok(page)
}

/// The roster of a group the player has accepted.
pub async fn roster(group_id: &str) -> Result<Roster, PokerError> {
    let data: Value = api::get(&format!("{}/groups/{}", BASE, group_id), Auth::Bearer).await?;
    roster_from(&data).ok_or_else(unreadable)
}

/// One game, fresh.
pub async fn game(game_id: &str) -> Result<Game, PokerError> {
    let data: Value = api::get(&format!("{}/games/{}", BASE, game_id), Auth::Bearer).await?;
    Game::from(&data).ok_or_else(unreadable)
}

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------

pub fn validate_name(name: &str) -> Result<(), String> {
    match name.trim().chars().count() {
        0 => Err("Enter a name".to_string()),
        length if length < NAME_MIN => Err(format!("Use at least {} characters", NAME_MIN)),
        length if length > NAME_MAX => Err(format!("Use at most {} characters", NAME_MAX)),
        _ => Ok(()),
    }
}

/// Create a group; the answer is its id.
pub async fn create_group(name: &str) -> Result<String, PokerError> {
    let data: Value = api::post(&format!("{}/groups", BASE), &json!({ "name": name.trim() }), Auth::Bearer).await?;
    optional(&data, "id").ok_or_else(unreadable)
}

/// The body of an invitation. `None` unless it names 1–20 distinct players.
pub fn invite_body(player_ids: &[String], role: Role) -> Option<Value> {
    let mut ids: Vec<&String> = Vec::new();
    for id in player_ids {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() || ids.len() > INVITE_MAX || ids.len() != player_ids.len() || role == Role::Owner {
        return None;
    }
    Some(json!({ "playerIds": ids, "role": role.wire() }))
}

/// Invite accepted friends (owner). All or nothing: one ineligible id
/// refuses the batch with 409. The answer is how many were invited; the
/// tickets in it are not kept here (the roster carries them for the owner).
pub async fn invite(group_id: &str, player_ids: &[String], role: Role) -> Result<usize, PokerError> {
    let body = invite_body(player_ids, role).ok_or_else(|| PokerError::GameError(format!("Choose 1 to {} friends.", INVITE_MAX)))?;
    let data: Value = api::post(&format!("{}/groups/{}/invite", BASE, group_id), &body, Auth::Bearer).await?;
    Ok(data.get("invitations").and_then(Value::as_array).map(Vec::len).unwrap_or(player_ids.len()))
}

/// What is done with a ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketAction {
    Accept,
    Decline,
    Leave,
    Revoke,
}

impl TicketAction {
    pub fn wire(self) -> &'static str {
        match self {
            TicketAction::Accept => "accept",
            TicketAction::Decline => "decline",
            TicketAction::Leave => "leave",
            TicketAction::Revoke => "revoke",
        }
    }
}

/// The answer to leaving or revoking. `synchronized == false`: an open
/// table could not be told at once; access is checked again on the next
/// table input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TicketReceipt {
    pub synchronized: bool,
}

pub async fn use_ticket(group_id: &str, action: TicketAction, ticket: &Ticket) -> Result<TicketReceipt, PokerError> {
    let data: Value = api::post(
        &format!("{}/groups/{}/{}", BASE, group_id, action.wire()),
        &json!({ "ticket": ticket.value() }),
        Auth::Bearer,
    )
    .await?;
    Ok(TicketReceipt { synchronized: data.get("synchronized").and_then(Value::as_bool).unwrap_or(true) })
}

/// Archive a group (owner). Open cash games must be closed first.
pub async fn archive(group_id: &str) -> Result<(), PokerError> {
    let _: Value = api::post(&format!("{}/groups/{}/archive", BASE, group_id), &json!({}), Auth::Bearer).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Home games
// ---------------------------------------------------------------------------

/// A field of the forms here, named as the server names it in `error.field`.
pub type FieldErrors = Vec<(&'static str, String)>;

/// The home-game form, as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct NightDraft {
    pub name: String,
    pub game_type: String,
    pub betting_structure: String,
    pub max_players: String,
    pub min_buy_in: String,
    pub max_buy_in: String,
    pub big_blind: String,
    pub time_bank: String,
    /// False: one game right now. True: a series.
    pub scheduled: bool,
    pub frequency: String,
    /// `YYYY-MM-DDTHH:MM` on the wall clock of `time_zone`.
    pub first_local: String,
    /// `YYYY-MM-DD`, inclusive.
    pub ends_on: String,
    pub time_zone: String,
}

fn typed_whole(text: &str) -> Option<i64> {
    let cleaned = text.trim().replace(',', "");
    (!cleaned.is_empty() && cleaned.len() <= 9 && cleaned.bytes().all(|b| b.is_ascii_digit()))
        .then(|| cleaned.parse::<i64>().ok())
        .flatten()
}

impl NightDraft {
    /// The server's defaults.
    pub fn new(time_zone: String) -> Self {
        Self {
            name: String::new(),
            game_type: "texas_holdem".to_string(),
            betting_structure: "no_limit".to_string(),
            max_players: "6".to_string(),
            min_buy_in: "100".to_string(),
            max_buy_in: "500".to_string(),
            big_blind: "2".to_string(),
            time_bank: "30".to_string(),
            scheduled: false,
            frequency: "weekly".to_string(),
            first_local: String::new(),
            ends_on: String::new(),
            time_zone,
        }
    }

    /// How many nights the schedule makes, counted on the calendar the way
    /// the server does (a month without the day uses its last day). `None`
    /// while the dates cannot be read.
    pub fn nights(&self) -> Option<usize> {
        let first = LocalTime::parse(&self.first_local)?;
        let last = LocalTime::parse_date(&self.ends_on)?;
        if last.days() < first.days() {
            return Some(0);
        }
        let mut count = 0usize;
        for index in 0..400i64 {
            let days = match self.frequency.as_str() {
                "weekly" => first.days() + 7 * index,
                "biweekly" => first.days() + 14 * index,
                "monthly" => {
                    let months = first.year * 12 + (first.month as i64 - 1) + index;
                    let (year, month) = (months.div_euclid(12), months.rem_euclid(12) as u32 + 1);
                    let last_day = match month {
                        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                        4 | 6 | 9 | 11 => 30,
                        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
                        _ => 28,
                    };
                    LocalTime { year, month, day: first.day.min(last_day), hour: 0, minute: 0 }.days()
                }
                _ => return None,
            };
            if days > last.days() {
                break;
            }
            count += 1;
        }
        Some(count)
    }

    /// What the server would refuse, by field. `now_there` is the wall
    /// clock in the chosen zone right now.
    pub fn problems(&self, now_there: Option<LocalTime>, zone_ok: bool) -> FieldErrors {
        let mut errors = FieldErrors::new();
        if let Err(message) = validate_name(&self.name) {
            errors.push(("name", message));
        }
        let between = |errors: &mut FieldErrors, field: &'static str, text: &str, low: i64, high: i64, what: &str| -> Option<i64> {
            match typed_whole(text) {
                Some(value) if (low..=high).contains(&value) => Some(value),
                _ => {
                    errors.push((field, format!("{} must be a whole number from {} to {}", what, leagues::group(low), leagues::group(high))));
                    None
                }
            }
        };
        between(&mut errors, "maxPlayers", &self.max_players, 2, 10, "Seats");
        let min = between(&mut errors, "minBuyIn", &self.min_buy_in, 10, 50_000, "The smallest buy-in");
        let max = between(&mut errors, "maxBuyIn", &self.max_buy_in, 10, 50_000, "The largest buy-in");
        let blind = between(&mut errors, "bigBlind", &self.big_blind, 2, 50_000, "The big blind");
        between(&mut errors, "timeBank", &self.time_bank, 5, 120, "Seconds to act");
        if let (Some(min), Some(max)) = (min, max) {
            if max < min {
                errors.push(("maxBuyIn", "This cannot be less than the smallest buy-in".to_string()));
            }
        }
        if let (Some(min), Some(blind)) = (min, blind) {
            if blind > min {
                errors.push(("bigBlind", "The big blind cannot be more than the smallest buy-in".to_string()));
            }
        }
        if self.scheduled {
            if !zone_ok {
                errors.push(("timeZone", "Choose a time zone from the list, for example America/New_York".to_string()));
            }
            if !matches!(self.frequency.as_str(), "weekly" | "biweekly" | "monthly") {
                errors.push(("frequency", "Choose how often the game repeats".to_string()));
            }
            let first = LocalTime::parse(&self.first_local);
            match (first, now_there) {
                (None, _) => errors.push(("firstLocal", "Enter the date and time of the first night".to_string())),
                (Some(first), Some(now)) if first.minutes() <= now.minutes() => {
                    errors.push(("firstLocal", "The first night must be in the future".to_string()))
                }
                (Some(first), Some(now)) if first.days() - now.days() > WINDOW_DAYS => {
                    errors.push(("firstLocal", format!("The first night must be within {} days", WINDOW_DAYS)))
                }
                _ => {}
            }
            match (LocalTime::parse_date(&self.ends_on), first) {
                (None, _) => errors.push(("endsOn", "Enter the date of the last night (it is included)".to_string())),
                (Some(last), Some(first)) if last.days() < first.days() => {
                    errors.push(("endsOn", "The last date cannot be before the first night".to_string()))
                }
                _ => {}
            }
            if let Some(nights) = self.nights() {
                if nights > NIGHTS_MAX {
                    errors.push(("endsOn", format!("That is {} nights; one request can schedule {} at most. Choose an earlier last date.", nights, NIGHTS_MAX)));
                }
            }
        }
        errors
    }

    /// `POST /nights` body. `None` while a number or date cannot be read.
    pub fn body(&self, group_id: &str) -> Option<Value> {
        let mut body = json!({
            "groupId": group_id,
            "name": self.name.trim(),
            "gameType": self.game_type,
            "bettingStructure": self.betting_structure,
            "maxPlayers": typed_whole(&self.max_players)?,
            "minBuyIn": typed_whole(&self.min_buy_in)?,
            "maxBuyIn": typed_whole(&self.max_buy_in)?,
            "bigBlind": typed_whole(&self.big_blind)?,
            "timeBank": typed_whole(&self.time_bank)?,
        });
        if self.scheduled {
            body["schedule"] = json!({
                "frequency": self.frequency,
                "firstLocal": LocalTime::parse(&self.first_local)?.input_value(),
                "endsOn": LocalTime::parse_date(&self.ends_on)?.date_value(),
                "timeZone": self.time_zone.trim(),
            });
        }
        Some(body)
    }
}

/// What creating games answered: the ids and start times.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Created {
    pub series: String,
    /// (game id, start in UTC milliseconds).
    pub occurrences: Vec<(String, f64)>,
}

pub fn created_from(data: &Value) -> Created {
    Created {
        series: text(data, "series"),
        occurrences: data
            .get("occurrences")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|row| Some((optional(row, "id")?, number(row, "startsAt")?))).collect())
            .unwrap_or_default(),
    }
}

/// Create an immediate home game or a series (group owner).
pub async fn create_night(body: &Value) -> Result<Created, PokerError> {
    let data: Value = api::post(&format!("{}/nights", BASE), body, Auth::Bearer).await?;
    Ok(created_from(&data))
}

/// The body of a club competition. `opponent` is the other club's UUID
/// (never a join code); `None` keeps it inside the host club.
pub fn competition_body(club_id: &str, opponent: Option<&str>, tournament: Value) -> Value {
    let mut body = json!({ "clubId": club_id, "tournament": tournament });
    if let Some(opponent) = opponent {
        body["opponentId"] = json!(opponent);
    }
    body
}

/// Propose a competition (owner or manager of the host club).
pub async fn create_competition(body: &Value) -> Result<Created, PokerError> {
    let data: Value = api::post(&format!("{}/competitions", BASE), body, Auth::Bearer).await?;
    Ok(created_from(&data))
}

/// True for the UUID form a club id has. A club's join code is not a UUID
/// and is refused here, before anything is sent.
pub fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// A change to one game that needs its current revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameAction {
    Cancel,
    Approve,
    Decline,
}

impl GameAction {
    pub fn wire(self) -> &'static str {
        match self {
            GameAction::Cancel => "cancel",
            GameAction::Approve => "approve",
            GameAction::Decline => "decline",
        }
    }
}

pub async fn act(game_id: &str, action: GameAction, revision: i64) -> Result<(), PokerError> {
    let _: Value = api::post(&format!("{}/games/{}/{}", BASE, game_id, action.wire()), &json!({ "revision": revision }), Auth::Bearer).await?;
    Ok(())
}

/// Move one future, unopened night.
pub async fn move_night(game_id: &str, revision: i64, first_local: &str, time_zone: &str) -> Result<(), PokerError> {
    let body = json!({ "revision": revision, "firstLocal": first_local, "timeZone": time_zone.trim() });
    let _: Value = api::post(&format!("{}/games/{}/move", BASE, game_id), &body, Auth::Bearer).await?;
    Ok(())
}

/// Open a game at or after its start. Safe to send again after an
/// interruption: concurrent callers get the same table id. Creates no seat
/// and moves no chips.
pub async fn open(game_id: &str) -> Result<String, PokerError> {
    let data: Value = api::post(&format!("{}/games/{}/open", BASE, game_id), &json!({}), Auth::Bearer).await?;
    Ok(optional(&data, "tableId").unwrap_or_else(|| game_id.to_string()))
}

/// Close an opened home game's empty table (group owner).
pub async fn close_table(table_id: &str) -> Result<(), PokerError> {
    let _: Value = api::post(&format!("/api/tables/{}/close", table_id), &json!({}), Auth::Bearer).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// What was being done when a request was refused: the one conflict code
/// means different things for different actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Reading,
    CreateGroup,
    Invite,
    Accept,
    Decline,
    Leave,
    Revoke,
    Archive,
    CreateNight,
    CreateCompetition,
    Move,
    Cancel,
    Approve,
    DeclineChallenge,
    Open,
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub text: String,
    pub code: Option<String>,
    /// The field `INVALID_COMMUNITY_INPUT` named.
    pub field: Option<String>,
    /// The request may or may not have arrived.
    pub no_answer: bool,
    /// 409 or 404: what is on screen is out of date; read the dashboard
    /// again before anything else.
    pub stale: bool,
}

/// The sentence for a field the server refused.
pub fn field_text(field: &str) -> String {
    match field {
        "name" => format!("Use a name of {} to {} characters.", NAME_MIN, NAME_MAX),
        "playerIds" => format!("Choose 1 to {} different friends; you cannot invite yourself.", INVITE_MAX),
        "ticket" => "This invitation could not be read. Refresh and try again.".to_string(),
        "schedule" | "frequency" | "endsOn" => format!("The schedule was refused: it must be weekly, every two weeks or monthly, start in the future within {} days, and make 1 to {} nights.", WINDOW_DAYS, NIGHTS_MAX),
        "firstLocal" => "That date and time was refused. Use a future date and time in the chosen time zone.".to_string(),
        "timeZone" => "That time zone was refused. Choose one from the list, for example America/New_York.".to_string(),
        "minBuyIn" => "The buy-ins were refused: the largest cannot be less than the smallest, and the smallest cannot be less than the big blind.".to_string(),
        "maxBuyIn" => "The largest buy-in must be a whole number from 10 to 50,000.".to_string(),
        "bigBlind" => "The big blind must be a whole number, 2 or more.".to_string(),
        "maxPlayers" => "The number of seats or players was refused.".to_string(),
        "timeBank" => "Seconds to act must be from 5 to 120.".to_string(),
        "opponentId" => "The other club was refused: it must be a different club, given by its club ID, and a two-club competition needs an even number of places.".to_string(),
        "tournament" => "The tournament settings were refused: check the field size, seats per table, first big blind and that the prizes total 100% from largest to smallest.".to_string(),
        "clubId" | "groupId" => "The group or club was not recognised. Refresh and start again.".to_string(),
        "offset" | "query" | "body" => "The request was not accepted. Refresh the page and try again.".to_string(),
        other => format!("The server did not accept \"{}\".", other),
    }
}

fn conflict_text(doing: Doing) -> &'static str {
    match doing {
        Doing::CreateGroup => "The group was not created: you can own at most 10 active groups. Archive one you no longer use.",
        Doing::Invite => "Nobody was invited. Every person must be an accepted friend who is not already in the group or invited, neither of you may have blocked the other, and a group holds 50 people including pending guests. One person who does not qualify stops the whole batch.",
        Doing::Accept | Doing::Decline => "This invitation is no longer open: it was withdrawn, already answered, or the group is gone.",
        Doing::Leave => "You are no longer a member of this group.",
        Doing::Revoke => "That person is no longer in the group or invited.",
        Doing::Archive => "The group was not archived. Close its open games first, then try again.",
        Doing::Move => "The night was not moved: it was changed by someone else, has already started, or is no longer scheduled.",
        Doing::Cancel => "Nothing was cancelled: the game was changed by someone else or has already been opened.",
        Doing::Approve | Doing::DeclineChallenge => "The challenge was already answered, changed or withdrawn.",
        Doing::Open => "The game cannot be opened right now: its start time has not come, it was cancelled or closed, or your role only allows watching once someone else opens it.",
        Doing::Close => "The table can be closed only when nobody is seated.",
        Doing::CreateNight | Doing::CreateCompetition => "Nothing was created: a limit was reached (48 games a day per organiser) or the group or club changed.",
        Doing::Reading => "This changed on the server.",
    }
}

fn forbidden_text(doing: Doing) -> &'static str {
    match doing {
        Doing::CreateNight => "Only the group's owner can create its games.",
        Doing::CreateCompetition => "Nothing was proposed. You must be an owner or manager of the host club, and the other club must exist, be active and have an owner or manager other than you.",
        Doing::Invite | Doing::Revoke | Doing::Archive => "Only the group's owner can do that.",
        Doing::Leave | Doing::Accept | Doing::Decline => "That is not something your role in this group can do.",
        Doing::Approve | Doing::DeclineChallenge => "Only an owner or manager of the challenged club, other than the person who proposed it, can answer.",
        Doing::Open => "Only a manager of the host club can open this competition.",
        Doing::Close => "Only the group's owner can close the table.",
        _ => "Only the organiser can do that.",
    }
}

const GONE: &str = "This is no longer available to you: it was archived or cancelled, or your access ended.";

/// The request got no answer: the connection failed, or the browser could
/// not read one although the server is up. For a write, it may or may not
/// have been carried out.
pub fn unanswered(error: &PokerError) -> bool {
    match error {
        PokerError::NetworkError(_) => true,
        PokerError::GameError(message) => message == api::BROWSER_REFUSED_MESSAGE,
        _ => false,
    }
}

pub fn failure(error: &PokerError, doing: Doing) -> Failure {
    let code = api::error_code(error);
    let field = api::error_field(error);
    let status = api::error_status(error);
    let no_answer = unanswered(error);
    let launch = crate::components::lobby::lobby_data::coded_refusal(error);
    let text = match (code.as_deref(), status) {
        _ if no_answer => "The server did not answer. Refresh to see whether it went through before trying again.".to_string(),
        _ if launch.is_some() => launch.unwrap_or_default(),
        (Some("INVALID_COMMUNITY_INPUT"), _) => field_text(field.as_deref().unwrap_or("body")),
        (Some("COMMUNITY_FORBIDDEN"), _) => forbidden_text(doing).to_string(),
        (Some("COMMUNITY_NOT_FOUND"), _) => GONE.to_string(),
        (Some("COMMUNITY_CONFLICT"), _) => conflict_text(doing).to_string(),
        (_, Some(429)) => match api::retry_after_seconds(error) {
            Some(seconds) => format!("Too many requests. Try again in {} seconds.", seconds.max(1)),
            None => "Too many requests. Try again in a minute.".to_string(),
        },
        (_, Some(403)) => forbidden_text(doing).to_string(),
        (_, Some(409)) => conflict_text(doing).to_string(),
        (_, Some(404)) => GONE.to_string(),
        _ => match error {
            PokerError::GameError(message) | PokerError::AuthenticationError(message) | PokerError::NetworkError(message) => message.clone(),
            other => other.to_string(),
        },
    };
    let stale = matches!(status, Some(404) | Some(409)) || matches!(code.as_deref(), Some("COMMUNITY_CONFLICT") | Some("COMMUNITY_NOT_FOUND"));
    Failure { text, code, field, no_answer, stale }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROUP: &str = "f354f569-4e8e-49c9-a614-ba3c32a831fb";
    const SECRET: &str = "0b9d2f7a-1111-4222-8333-444455556666";

    fn dashboard_value() -> Value {
        // As recorded from staging (a7df43d41f70); the ticket is a stand-in.
        json!({
            "groups": [
                {"id": GROUP, "name": "pt group 907655", "owner": "2f579c69-c8f7-40d3-9d79-a83eb06d30fd", "ownerName": "pt_ca907655",
                 "accepted": null, "ticket": SECRET, "role": "player"},
                {"id": "11111111-4e8e-49c9-a614-ba3c32a831fb", "name": "pt mine", "owner": "me", "ownerName": "pt_me",
                 "accepted": 1798719910568i64, "ticket": SECRET, "role": "owner"}
            ],
            "games": [
                {"id": "4dcecea6-e5c0-4f18-b87e-6b35eb6c81b5", "series": "509962e2-7ec8-4aea-ba6f-189da1e6926a",
                 "organizer": "2f579c69-c8f7-40d3-9d79-a83eb06d30fd", "circle": GROUP, "home": null, "away": null,
                 "state": "scheduled", "revision": 1, "starts": 1799020800000i64, "zone": "America/New_York",
                 "homeName": null, "awayName": null,
                 "settings": {"name": "pt series 907655", "gameType": "texas_holdem", "bettingStructure": "no_limit", "maxPlayers": 6,
                              "minBuyIn": 100, "maxBuyIn": 500, "bigBlind": 2, "timeBank": 30},
                 "summary": null, "canManage": false, "canRespond": false},
                {"id": "72c71c5d-41f6-4717-9b1a-0e14132818f7", "series": "d31c44db", "organizer": "x", "circle": "11111111-4e8e-49c9-a614-ba3c32a831fb",
                 "home": null, "away": null, "state": "open", "revision": 1, "starts": 1798719913575i64, "zone": "UTC",
                 "settings": {"name": "pt night", "gameType": "omaha", "bettingStructure": "pot_limit", "maxPlayers": 6,
                              "minBuyIn": 100, "maxBuyIn": 500, "bigBlind": 2, "timeBank": 30},
                 "summary": {"id": "72c71c5d", "name": "pt night", "private": true, "format": "cash", "players": 1, "online": 0,
                             "sockets": 0, "spectators": 0, "status": "waiting", "handNumber": 4, "tableCount": 1},
                 "canManage": true, "canRespond": false},
                {"id": "c0c0c0c0-41f6-4717-9b1a-0e14132818f7", "series": "s", "organizer": "x", "circle": null,
                 "home": "h", "away": "a", "homeName": "pt hosts", "awayName": "pt guests", "state": "proposed", "revision": 1,
                 "starts": 1798719913575i64, "zone": "UTC",
                 "settings": {"name": "pt cup", "buyIn": 100, "maxPlayers": 8, "minPlayers": 2, "bigBlind": 2, "prizePercentages": [70, 30]},
                 "summary": null, "canManage": false, "canRespond": true},
                {"name": "no id"}
            ],
            "hasMore": true,
            "offset": 0
        })
    }

    #[test]
    fn the_dashboard_is_read_as_recorded() {
        let dashboard = dashboard_from(&dashboard_value());
        assert_eq!((dashboard.groups.len(), dashboard.games.len(), dashboard.has_more, dashboard.offset), (2, 3, true, 0));
        let invitation = dashboard.invitations();
        assert_eq!(invitation.len(), 1);
        assert_eq!((invitation[0].name.as_str(), invitation[0].owner_name.as_str(), invitation[0].role), ("pt group 907655", "pt_ca907655", Role::Player));
        assert!(invitation[0].ticket.is_some());
        assert_eq!(dashboard.my_groups().len(), 1);
        assert_eq!(dashboard.owned("me"), 1);
        let night = &dashboard.games[0];
        assert_eq!((night.kind(), night.revision, night.zone.as_str(), night.starts), (Kind::HomeGame, 1, "America/New_York", 1799020800000.0));
        assert_eq!((night.settings.min_buy_in, night.settings.max_buy_in, night.settings.big_blind), (100, 500, 2));
        assert_eq!(night.settings.game_words(), "No-limit Texas Hold'em");
        assert!(night.summary.is_none() && !night.can_manage);
        let open = &dashboard.games[1];
        assert!(open.is_open() && open.can_manage);
        assert_eq!(open.settings.game_words(), "Pot-limit Omaha");
        assert_eq!(open.summary.as_ref().map(|summary| (summary.players, summary.hand_number)), Some((1, 4)));
        let challenge = &dashboard.games[2];
        assert_eq!(challenge.kind(), Kind::ClubChallenge);
        assert!(challenge.can_respond);
        assert_eq!((challenge.home_name.as_deref(), challenge.away_name.as_deref()), (Some("pt hosts"), Some("pt guests")));
        assert_eq!((challenge.settings.buy_in, challenge.settings.prize_percentages.clone()), (100, vec![70, 30]));
        // Nothing readable is still a dashboard.
        assert_eq!(dashboard_from(&json!({})), Dashboard::default());
    }

    #[test]
    fn a_ticket_never_shows_in_debug_output() {
        let dashboard = dashboard_from(&dashboard_value());
        let printed = format!("{:?}", dashboard);
        assert!(!printed.contains(SECRET), "{}", printed);
        assert!(printed.contains("<ticket>"));
        let roster = roster_from(&json!({"id": GROUP, "name": "pt g", "owner": "o", "ownerName": "pt_o", "accepted": 5, "role": "owner", "ticket": SECRET,
            "members": [{"playerId": "o", "username": "pt_o", "accepted": 5, "role": "owner", "ticket": SECRET},
                        {"playerId": "b", "username": "pt_b", "accepted": null, "role": "viewer", "ticket": SECRET},
                        {"playerId": "c", "username": "pt_c", "accepted": 7, "role": "player", "ticket": null}]})).unwrap();
        assert!(!format!("{:?}", roster).contains(SECRET));
        assert_eq!(roster.size(), 3);
        assert_eq!((roster.members[1].role, roster.members[1].accepted), (Role::Viewer, None));
        assert!(roster.members[1].ticket.is_some() && roster.members[2].ticket.is_none());
        assert!(roster_from(&json!({"members": []})).is_none());
    }

    #[test]
    fn pages_merge_by_id() {
        let mut held = dashboard_from(&dashboard_value());
        let page = dashboard_from(&json!({
            "groups": [{"id": GROUP, "name": "pt group 907655", "owner": "o", "ownerName": "pt_o", "accepted": 9, "role": "player"},
                       {"id": "new-group", "name": "pt later", "owner": "o", "ownerName": "pt_o", "accepted": 9, "role": "viewer"}],
            "games": [{"id": "4dcecea6-e5c0-4f18-b87e-6b35eb6c81b5", "state": "cancelled", "revision": 2, "starts": 1, "settings": {}},
                      {"id": "another", "state": "scheduled", "revision": 1, "starts": 2, "settings": {}}],
            "hasMore": false, "offset": 50}));
        held.merge(page);
        assert_eq!((held.groups.len(), held.games.len(), held.offset, held.has_more), (3, 4, 50, false));
        assert!(held.invitations().is_empty(), "the newer row replaced the invitation");
        assert_eq!((held.games[0].state.as_str(), held.games[0].revision), ("cancelled", 2));
        assert_eq!(held.groups[2].role, Role::Viewer);
    }

    #[test]
    fn the_role_at_a_table_comes_from_the_group_of_its_game() {
        let mut book = RoleBook::default();
        let page = dashboard_from(&dashboard_value());
        assert!(book.note(&page));
        // The open night belongs to the group the player owns.
        assert_eq!(book.role_at("72c71c5d-41f6-4717-9b1a-0e14132818f7"), Some(Role::Owner));
        // An invitation that is not accepted gives no role at its group's games.
        assert_eq!(book.role_at("4dcecea6-e5c0-4f18-b87e-6b35eb6c81b5"), None);
        // A competition is not a group's game; an unknown table is unknown.
        assert_eq!(book.role_at("c0c0c0c0-41f6-4717-9b1a-0e14132818f7"), None);
        assert_eq!(book.role_at("somewhere-else"), None);
        assert!(!book.note(&page), "the same page changes nothing");
        // Accepted as a viewer: watch only.
        let accepted = dashboard_from(&json!({"groups": [{"id": GROUP, "name": "g", "owner": "o", "accepted": 9, "role": "viewer"}], "games": [], "hasMore": false, "offset": 0}));
        assert!(book.note(&accepted));
        assert_eq!(book.role_at("4dcecea6-e5c0-4f18-b87e-6b35eb6c81b5"), Some(Role::Viewer));
        assert!(!Role::Viewer.can_sit() && Role::Player.can_sit() && Role::Owner.can_sit());
        // A complete first page without the owned group: that membership is gone.
        book.replace_groups(&accepted);
        assert_eq!(book.role_at("72c71c5d-41f6-4717-9b1a-0e14132818f7"), None);
        assert_eq!(book.role_at("4dcecea6-e5c0-4f18-b87e-6b35eb6c81b5"), Some(Role::Viewer));
        // A page that is not the whole list removes nothing.
        let partial = dashboard_from(&json!({"groups": [], "games": [], "hasMore": true, "offset": 0}));
        book.replace_groups(&partial);
        assert_eq!(book.role_at("4dcecea6-e5c0-4f18-b87e-6b35eb6c81b5"), Some(Role::Viewer));
    }

    #[test]
    fn what_can_be_done_with_a_game() {
        let dashboard = dashboard_from(&dashboard_value());
        let mut night = dashboard.games[0].clone();
        let before = night.starts - 1.0;
        let after = night.starts + 1.0;
        assert!(!night.can_open_now(before) && night.can_open_now(after));
        assert_eq!(night.state_label(before).1, "Scheduled");
        assert_eq!(night.state_label(after).1, "Ready to open");
        // Only who manages it moves or cancels, and only before it opens.
        assert!(!night.can_move(before) && !night.can_cancel());
        night.can_manage = true;
        assert!(night.can_move(before) && !night.can_move(after) && night.can_cancel());
        night.state = "opening".to_string();
        assert!(night.can_open_now(after) && !night.can_cancel() && !night.can_move(before));
        night.state = "open".to_string();
        assert!(!night.can_open_now(after) && !night.is_over());
        night.state = "cancelled".to_string();
        assert!(night.is_over() && !night.can_cancel());
        // A competition is never moved; a proposed one can be withdrawn by its host.
        let mut challenge = dashboard.games[2].clone();
        challenge.can_manage = true;
        assert!(challenge.can_cancel() && !challenge.can_move(0.0) && !challenge.can_open_now(f64::MAX));
    }

    #[test]
    fn times_are_shown_in_both_zones_when_they_differ() {
        let there = LocalTime::parse("2027-03-05T19:00");
        let here = LocalTime::parse("2027-03-06T01:00");
        assert_eq!(when_words(there, "America/New_York", here, "Europe/Berlin"), "Sat 6 Mar 2027, 01:00 your time (Fri 5 Mar 2027, 19:00 in America/New_York)");
        assert_eq!(when_words(there, "America/New_York", there, "America/New_York"), "Fri 5 Mar 2027, 19:00 (America/New_York)");
        assert_eq!(when_words(there, "UTC", there, "Etc/UTC"), "Fri 5 Mar 2027, 19:00 (Etc/UTC)");
        assert_eq!(when_words(there, "America/New_York", None, "Mars/Olympus"), "Fri 5 Mar 2027, 19:00 (America/New_York)");
    }

    #[test]
    fn invitations_are_one_to_twenty_distinct_people_and_never_owners() {
        let ids = |count: usize| (0..count).map(|index| format!("player-{}", index)).collect::<Vec<_>>();
        assert_eq!(invite_body(&ids(2), Role::Viewer), Some(json!({"playerIds": ["player-0", "player-1"], "role": "viewer"})));
        assert_eq!(invite_body(&ids(1), Role::Player).unwrap()["role"], "player");
        assert!(invite_body(&ids(20), Role::Player).is_some());
        assert!(invite_body(&ids(21), Role::Player).is_none());
        assert!(invite_body(&[], Role::Player).is_none());
        assert!(invite_body(&["a".to_string(), "a".to_string()], Role::Player).is_none());
        assert!(invite_body(&ids(1), Role::Owner).is_none());
    }

    fn draft() -> NightDraft {
        NightDraft { name: "pt Friday".to_string(), ..NightDraft::new("America/New_York".to_string()) }
    }

    #[test]
    fn an_immediate_game_sends_no_schedule() {
        let draft = draft();
        assert!(draft.problems(None, true).is_empty());
        assert_eq!(
            draft.body(GROUP),
            Some(json!({"groupId": GROUP, "name": "pt Friday", "gameType": "texas_holdem", "bettingStructure": "no_limit",
                        "maxPlayers": 6, "minBuyIn": 100, "maxBuyIn": 500, "bigBlind": 2, "timeBank": 30}))
        );
    }

    #[test]
    fn a_series_is_checked_like_the_server_checks_it() {
        let now = LocalTime::parse("2027-03-01T12:00");
        let mut draft = draft();
        draft.scheduled = true;
        draft.first_local = "2027-03-05T19:00".to_string();
        draft.ends_on = "2027-03-19".to_string();
        assert_eq!(draft.nights(), Some(3));
        assert!(draft.problems(now, true).is_empty(), "{:?}", draft.problems(now, true));
        assert_eq!(
            draft.body(GROUP).unwrap()["schedule"],
            json!({"frequency": "weekly", "firstLocal": "2027-03-05T19:00", "endsOn": "2027-03-19", "timeZone": "America/New_York"})
        );
        // The last date is inclusive; every two weeks; monthly on a short month.
        draft.frequency = "biweekly".to_string();
        assert_eq!(draft.nights(), Some(2));
        draft.frequency = "monthly".to_string();
        draft.first_local = "2027-01-31T19:00".to_string();
        draft.ends_on = "2027-04-30".to_string();
        assert_eq!(draft.nights(), Some(4), "31 Jan, 28 Feb, 31 Mar, 30 Apr");
        // More than twelve nights is refused before sending.
        draft.frequency = "weekly".to_string();
        draft.first_local = "2027-03-05T19:00".to_string();
        draft.ends_on = "2027-05-28".to_string();
        assert_eq!(draft.nights(), Some(13));
        assert!(draft.problems(now, true).iter().any(|(field, text)| *field == "endsOn" && text.contains("13 nights")));
        draft.ends_on = "2027-05-21".to_string();
        assert_eq!(draft.nights(), Some(12));
        assert!(draft.problems(now, true).is_empty());
        // Past, too far ahead, reversed, unknown zone.
        let fields = |draft: &NightDraft, zone_ok: bool| draft.problems(now, zone_ok).into_iter().map(|(field, _)| field).collect::<Vec<_>>();
        draft.first_local = "2027-03-01T11:59".to_string();
        assert!(fields(&draft, true).contains(&"firstLocal"));
        draft.first_local = "2028-03-05T19:00".to_string();
        draft.ends_on = "2028-03-05".to_string();
        assert!(fields(&draft, true).contains(&"firstLocal"));
        draft.first_local = "2027-03-05T19:00".to_string();
        draft.ends_on = "2027-03-04".to_string();
        assert_eq!(fields(&draft, true), vec!["endsOn"]);
        draft.ends_on = "2027-03-05".to_string();
        assert_eq!(fields(&draft, false), vec!["timeZone"]);
        draft.ends_on = "not a date".to_string();
        assert!(fields(&draft, true).contains(&"endsOn") && draft.body(GROUP).is_none());
    }

    #[test]
    fn table_settings_are_checked_before_sending() {
        let fields = |draft: &NightDraft| draft.problems(None, true).into_iter().map(|(field, _)| field).collect::<Vec<_>>();
        let mut draft = draft();
        draft.name = "pt".to_string();
        assert_eq!(fields(&draft), vec!["name"]);
        draft.name = "pt Friday".to_string();
        draft.max_players = "11".to_string();
        draft.min_buy_in = "600".to_string();
        assert_eq!(fields(&draft), vec!["maxPlayers", "maxBuyIn"]);
        draft.max_players = "2".to_string();
        draft.min_buy_in = "10".to_string();
        draft.big_blind = "12".to_string();
        assert_eq!(fields(&draft), vec!["bigBlind"]);
        draft.big_blind = "1".to_string();
        draft.time_bank = "4".to_string();
        draft.max_buy_in = "50,000".to_string();
        assert_eq!(fields(&draft), vec!["bigBlind", "timeBank"]);
        draft.big_blind = "10".to_string();
        draft.time_bank = "120".to_string();
        assert!(fields(&draft).is_empty());
        assert_eq!(draft.body(GROUP).unwrap()["maxBuyIn"], 50_000);
    }

    #[test]
    fn a_competition_names_the_other_club_by_id_only() {
        assert!(is_uuid(GROUP));
        for code in ["ABCD-EFGH", "PT7KQ2XM", "", "f354f569-4e8e-49c9-a614-ba3c32a831f", "f354f569x4e8e-49c9-a614-ba3c32a831fb"] {
            assert!(!is_uuid(code), "{}", code);
        }
        let tournament = json!({"name": "pt cup", "buyIn": 100});
        assert_eq!(competition_body("host", None, tournament.clone()), json!({"clubId": "host", "tournament": tournament}));
        assert_eq!(competition_body("host", Some(GROUP), tournament.clone())["opponentId"], GROUP);
        let created = created_from(&json!({"series": "s", "occurrences": [{"id": "g1", "startsAt": 5}, {"id": "g2"}]}));
        assert_eq!(created.occurrences, vec![("g1".to_string(), 5.0)]);
    }

    #[test]
    fn team_standings_are_read_when_the_server_reports_them() {
        let standings = standings_from(&json!({"standings": [
            {"teamId": "home", "entrants": 4, "points": 22, "prizes": 560, "place": 1},
            {"teamId": "away", "entrants": 4, "points": 14, "prizes": 240, "place": 2},
            {"points": 1}
        ]}));
        assert_eq!(standings.len(), 2);
        assert_eq!((standings[0].team_id.as_str(), standings[0].entrants, standings[0].points, standings[0].prizes, standings[0].place), ("home", 4, 22, 560, Some(1)));
        assert!(standings_from(&json!({})).is_empty());
    }

    #[test]
    fn a_lost_answer_is_told_apart_from_a_refusal() {
        let lost = PokerError::NetworkError("Could not reach the poker server".into());
        let unread = PokerError::GameError(api::BROWSER_REFUSED_MESSAGE.to_string());
        let refused = PokerError::GameError("Unavailable or changed. Refresh first.".into());
        assert!(unanswered(&lost) && unanswered(&unread) && !unanswered(&refused));
        for error in [&lost, &unread] {
            let failure = failure(error, Doing::CreateGroup);
            assert!(failure.no_answer && !failure.stale);
            assert!(failure.text.contains("did not answer") && failure.text.contains("before trying again"));
        }
    }

    #[test]
    fn refused_fields_have_a_sentence() {
        for field in ["name", "playerIds", "ticket", "schedule", "firstLocal", "timeZone", "minBuyIn", "opponentId", "tournament", "body", "offset"] {
            let text = field_text(field);
            assert!(!text.contains('$') && text.ends_with('.'), "{}: {}", field, text);
        }
        assert!(field_text("opponentId").contains("club ID"));
        assert!(field_text("somethingNew").contains("somethingNew"));
        // Every action has its own words for the one conflict code.
        let all = [Doing::Reading, Doing::CreateGroup, Doing::Invite, Doing::Accept, Doing::Decline, Doing::Leave, Doing::Revoke, Doing::Archive,
                   Doing::CreateNight, Doing::CreateCompetition, Doing::Move, Doing::Cancel, Doing::Approve, Doing::DeclineChallenge, Doing::Open, Doing::Close];
        for doing in all {
            assert!(!conflict_text(doing).is_empty() && !forbidden_text(doing).is_empty());
        }
        assert!(conflict_text(Doing::Invite).contains("whole batch"));
        assert!(conflict_text(Doing::Archive).contains("open games"));
    }
}
