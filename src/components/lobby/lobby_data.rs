// The lobby's data layer. Components only talk to the functions in this file,
// so the UI does not care which generation of the backend it is talking to.
//
// * Tables. The lobby never loads the whole listing. `load_lobby` reads ONE
//   page of `/api/lobby/tables`, filtered and ordered by the server
//   (`occupiedOnly`, `hasSeats`, `search`, `minStakes`/`maxStakes`,
//   `game_type`, `sort`, `limit`, `cursor`; filtering precedes paging and
//   `pagination.total` counts the filtered tables). "Show more" reads the
//   next page; a periodic refresh re-reads one page-sized block of what is
//   on screen. The default view is live (occupied) tables.
//   `GET /api/tables/:id` is asked for the tables this browser remembers
//   (created or joined here; private tables are never listed): all of them
//   on a full load (first load, manual refresh, once a minute), and on the
//   refreshes in between only where the player sits or the seat count
//   changed. The server has no filter for the table size; that one filter
//   narrows the loaded rows in the browser and the page says so.
//   On the old backend, which has no listing, the remembered ids are the list.
// * Friends. `load_social` and the `*_friend*` functions use `/api/friends/*`.
//   Sent requests come from `/api/friends/requests/sent`; a server without
//   that endpoint gets a browser-kept list instead (`sent_requests`). On the
//   old backend, which has no friends API, browser-only favourites stand in.
//   Blocks (`/api/friends/block`, `/api/friends/blocked`), private notes
//   (`/api/notes`), player search (`/api/players/search`) and the leaderboard
//   (`/api/leaderboards`) are used where the server has them.
// * Profiles. `fetch_profile` reads `/api/profiles/:id` (public profiles only)
//   and `fetch_statistics` reads `/api/players/:id/statistics`.
use std::cell::Cell;

use futures::future::join_all;
use gloo_storage::{LocalStorage, Storage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasm_bindgen::{JsCast, JsValue};

use crate::services::api::{self, Auth};
use crate::services::protocol::{game_type_from_wire, game_type_to_wire, PlayerDto, TableConfig};
use crate::services::table_service;
use crate::types::{GameRoom, GameType, PokerError, RoomConfig, RoomFilter};

const FAVOURITES_KEY: &str = "primo_poker_favourite_players";
const SENT_REQUESTS_KEY: &str = "primo_poker_sent_friend_requests";
// v3: the default became "live tables only" (empty tables are opt-in).
const FILTER_KEY: &str = "primo_poker_room_filters_v3";
const SORT_KEY: &str = "primo_poker_room_sort";
/// Tables per listing page ("Show more" adds one page).
pub const LISTING_PAGE_SIZE: usize = 30;
/// The most rows the server gives in one read; a refresh never asks more.
pub const LISTING_MAX_LIMIT: usize = 100;
/// An empty table the player visited stays in "Tables you visited" this
/// long after its last activity in the live view (the server's own rule for
/// keeping an idle empty table listed).
const EMPTY_GRACE_MS: f64 = 10.0 * 60_000.0;
/// Occupied tables the browser does not remember whose players are looked up
/// per full load.
const EXTRA_DETAIL_LOOKUPS: usize = 6;
/// Most listed tables asked per full load for a betting structure the listing left null.
const BETTING_LOOKUPS: usize = 8;

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// A player seated at a table, as reported by `GET /api/tables/:id`.
#[derive(Debug, Clone, PartialEq)]
pub struct SeatedPlayer {
    pub id: String,
    pub username: String,
    pub chips: i64,
    /// Seat index, 0-based.
    pub seat: i64,
}

/// One table in the lobby list.
#[derive(Debug, Clone, PartialEq)]
pub struct LobbyTable {
    pub room: GameRoom,
    /// Who is seated. Only filled when `players_known`; the public listing
    /// reports seat counts, not names.
    pub players: Vec<SeatedPlayer>,
    pub players_known: bool,
    /// `no_limit` / `pot_limit`, when known (the listing does not say).
    pub betting: Option<String>,
    /// A hand is being played right now.
    pub hand_in_progress: bool,
    /// Milliseconds since the epoch of the table's last activity, if reported.
    pub last_activity_ms: Option<f64>,
    /// Milliseconds since the epoch the table was created, if reported.
    pub created_ms: Option<f64>,
    /// The id is in this browser's remembered list, so it can be removed from it.
    pub remembered: bool,
    /// The table is in the server's public listing.
    pub listed: bool,
    /// Table statistics from the listing (0 when the server has none yet).
    pub avg_pot: i64,
    pub hands_per_hour: i64,
    /// Players on this table's waitlist (`waitingList`).
    pub waiting: i64,
    /// Seats a player can take right now (`seats.available`): free seats
    /// minus those reserved or held for waiting players. `None` when the
    /// row does not say (a table looked up by id, an old server).
    pub available: Option<i64>,
}

impl LobbyTable {
    pub fn is_full(&self) -> bool {
        self.room.current_players >= self.room.max_players
    }

    /// Every free seat is reserved or held for a waiting player: an
    /// ordinary join would be refused with `SEAT_HELD`.
    pub fn seats_held(&self) -> bool {
        !self.is_full() && self.available.is_some_and(|available| available <= 0)
    }

    pub fn seat_of(&self, player_id: &str) -> Option<&SeatedPlayer> {
        self.players.iter().find(|p| p.id == player_id)
    }
}

/// A remembered table id that could not be shown.
#[derive(Debug, Clone, PartialEq)]
pub struct StaleTable {
    pub id: String,
    /// True when the server answered that no such table exists; false when the
    /// lookup itself failed (network or server error).
    pub gone: bool,
    pub reason: String,
}

/// What one lobby load asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct LobbyRequest {
    pub query: ListingQuery,
    /// The block of the listing to read: rows `offset..offset + limit`.
    pub offset: usize,
    pub limit: usize,
    /// Look every remembered table up (first load, manual refresh, once a
    /// minute). Otherwise only where the player sits or the seat count moved.
    pub full: bool,
    /// The tables on screen now: what is not read again is carried over.
    pub previous: Vec<LobbyTable>,
    pub my_id: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LobbySnapshot {
    /// The key of the query this answers (`ListingQuery::key`); an answer to
    /// an older query is dropped by the page.
    pub query_key: String,
    pub offset: usize,
    pub limit: usize,
    /// Every remembered table was asked about (see `LobbyRequest::full`).
    pub full: bool,
    /// The rows of the block read, in the server's order.
    pub rows: Vec<LobbyTable>,
    /// How many public tables pass the filters on the server.
    pub total: usize,
    /// The tables this browser remembers, most recently visited first.
    pub mine: Vec<LobbyTable>,
    pub stale: Vec<StaleTable>,
    /// The server's public table listing answered, so the list is public
    /// tables and not just the ones this browser remembers.
    pub public_listing: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TableState {
    #[serde(default)]
    config: Option<TableConfig>,
    #[serde(default)]
    players: Vec<PlayerDto>,
    #[serde(default)]
    game_state: Option<Value>,
    #[serde(default)]
    is_active: bool,
    #[serde(default)]
    last_activity: Option<f64>,
}

fn says_not_found(message: &str) -> bool {
    message.to_lowercase().contains("not found")
}

/// Look one table up, with its seated players.
///
/// `Ok(None)` means the server has no table under this id: the current backend
/// answers 404 "Table not found"; the old one answered with a placeholder table
/// carrying a different id.
pub async fn fetch_table(table_id: &str) -> Result<Option<LobbyTable>, PokerError> {
    // Sent with the token when there is one: a club table answers its members
    // only, and says so with `clubId`, which is how the lobby tells it from a
    // table that is gone.
    let auth = if api::access_token().is_some() { Auth::Bearer } else { Auth::None };
    let raw: Value = match api::get(&format!("/api/tables/{}", table_id), auth).await {
        Ok(raw) => raw,
        Err(PokerError::GameError(message)) if says_not_found(&message) => return Ok(None),
        Err(error) => return Err(error),
    };
    if members_only(&raw) {
        // Club games live on their club's page and community games on the
        // Community page, never in this lobby.
        note_club_table(table_id);
        return Ok(None);
    }
    let state: TableState = serde_json::from_value(raw)?;
    let config = match state.config {
        Some(config) if config.id.is_empty() || config.id == table_id => config,
        _ => return Ok(None),
    };

    let mut players: Vec<SeatedPlayer> = state
        .players
        .iter()
        .map(|p| SeatedPlayer {
            id: p.id.clone(),
            username: p.username.clone(),
            chips: p.chips,
            seat: p.position,
        })
        .collect();
    players.sort_by_key(|p| p.seat);

    let hand_in_progress = state
        .game_state
        .as_ref()
        .and_then(|game| game.get("phase"))
        .and_then(Value::as_str)
        .map(|phase| !matches!(phase, "waiting" | "finished"))
        .unwrap_or(false);

    BETTING.with(|cache| {
        cache
            .borrow_mut()
            .insert(table_id.to_string(), config.betting_structure.clone())
    });

    Ok(Some(LobbyTable {
        room: GameRoom {
            id: table_id.to_string(),
            name: config.name.clone(),
            game_type: game_type_from_wire(&config.game_type),
            current_players: players.len() as u8,
            max_players: config.max_players,
            small_blind: config.small_blind,
            big_blind: config.big_blind,
            min_buy_in: config.min_buy_in,
            max_buy_in: config.max_buy_in,
            is_private: config.is_private,
            is_active: state.is_active,
            created_at: chrono::Utc::now(),
        },
        players,
        players_known: true,
        betting: Some(config.betting_structure.clone()),
        hand_in_progress,
        last_activity_ms: state.last_activity,
        created_ms: None,
        remembered: true,
        listed: false,
        avg_pot: 0,
        hands_per_hour: 0,
        waiting: 0,
        available: None,
    }))
}

/// One entry of `/api/lobby/tables` as a lobby table (seat counts, no names).
fn table_from_listing(entry: &Value) -> Option<LobbyTable> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let number = |value: Option<&Value>| value.and_then(Value::as_f64).map(|n| n as i64);
    let stakes = entry.get("stakes");
    let seats = entry.get("seats");
    let statistics = entry.get("statistics");
    let small_blind = number(stakes.and_then(|s| s.get("smallBlind")))
        .or_else(|| number(entry.get("smallBlind")))?;
    let big_blind = number(stakes.and_then(|s| s.get("bigBlind")))
        .or_else(|| number(entry.get("bigBlind")))?;
    let is_active = entry.get("isActive").and_then(Value::as_bool).unwrap_or(false);
    let created_ms = text("createdAt")
        .map(|created| js_sys::Date::parse(created))
        .filter(|ms| ms.is_finite());

    Some(LobbyTable {
        room: GameRoom {
            id: text("id").or_else(|| text("tableId"))?.to_string(),
            name: text("name")?.to_string(),
            game_type: game_type_from_wire(text("gameType").unwrap_or("texas_holdem")),
            current_players: number(seats.and_then(|s| s.get("occupied")))
                .or_else(|| number(entry.get("playerCount")))
                .unwrap_or(0)
                .clamp(0, 255) as u8,
            max_players: number(seats.and_then(|s| s.get("total")))
                .or_else(|| number(entry.get("maxPlayers")))
                .unwrap_or(9)
                .clamp(0, 255) as u8,
            small_blind,
            big_blind,
            min_buy_in: number(entry.get("minBuyIn")).unwrap_or(big_blind * 20),
            max_buy_in: number(entry.get("maxBuyIn")).unwrap_or(big_blind * 100),
            is_private: entry.get("isPrivate").and_then(Value::as_bool).unwrap_or(false),
            is_active,
            created_at: chrono::Utc::now(),
        },
        players: Vec::new(),
        players_known: false,
        betting: text("bettingStructure").map(str::to_string).or_else(|| {
            let id = text("id").or_else(|| text("tableId"))?;
            BETTING.with(|cache| cache.borrow().get(id).cloned())
        }),
        hand_in_progress: is_active,
        last_activity_ms: None,
        created_ms,
        remembered: false,
        listed: true,
        avg_pot: number(statistics.and_then(|s| s.get("avgPot"))).unwrap_or(0),
        hands_per_hour: number(statistics.and_then(|s| s.get("handsPerHour"))).unwrap_or(0),
        waiting: number(entry.get("waitingList")).unwrap_or(0),
        available: number(seats.and_then(|s| s.get("available"))),
    })
}

thread_local! {
    /// Betting structure by table id, learned from table lookups and creation.
    /// It never changes for a table; older listing rows report it as null.
    static BETTING: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// Whether `/api/lobby/tables` is worth asking again. The old backend does
    /// not have it, and is asked only once per page load.
    static LISTING_AVAILABLE: Cell<bool> = const { Cell::new(true) };
}

/// The filters, search text and order of the table list: what the server is
/// asked with.
#[derive(Debug, Clone, PartialEq)]
pub struct ListingQuery {
    pub filter: RoomFilter,
    pub search: String,
    pub sort: RoomSort,
}

/// The longest search text sent (a table name is at most this long).
pub const SEARCH_MAX: usize = 50;

fn percent_encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded
}

impl ListingQuery {
    pub fn search_text(&self) -> String {
        self.search.trim().chars().take(SEARCH_MAX).collect::<String>().to_lowercase()
    }

    /// The filter part of the query string (no paging). Every key appears at
    /// most once: the server refuses a repeated key.
    pub fn key(&self) -> String {
        let filter = &self.filter;
        let mut parts: Vec<String> = Vec::new();
        if !filter.show_empty_rooms {
            parts.push("occupiedOnly=true".to_string());
        }
        if !filter.show_full_rooms {
            parts.push("hasSeats=true".to_string());
        }
        let search = self.search_text();
        if !search.is_empty() {
            parts.push(format!("search={}", percent_encode(&search)));
        }
        // The server compares the big blind; a reversed range is refused, so
        // it is never sent.
        let (min, max) = match (filter.min_stakes, filter.max_stakes) {
            (Some(min), Some(max)) if min > max => (Some(max), Some(min)),
            range => range,
        };
        if let Some(min) = min.filter(|min| *min > 0) {
            parts.push(format!("minStakes={}", min));
        }
        if let Some(max) = max.filter(|max| *max > 0) {
            parts.push(format!("maxStakes={}", max));
        }
        // One game at a time; the server knows `texas_holdem` and `omaha`.
        match filter.game_types.first() {
            Some(GameType::TexasHoldem) => parts.push("game_type=texas_holdem".to_string()),
            Some(GameType::Omaha) => parts.push("game_type=omaha".to_string()),
            _ => {}
        }
        if let Some(sort) = self.sort.wire() {
            parts.push(format!("sort={}", sort));
        }
        parts.join("&")
    }

    /// `GET` path for rows `offset..offset + limit`.
    pub fn path(&self, limit: usize, offset: usize) -> String {
        let mut path = format!("/api/lobby/tables?limit={}", limit.clamp(1, LISTING_MAX_LIMIT));
        if offset > 0 {
            path.push_str(&format!("&cursor={}", offset));
        }
        let key = self.key();
        if !key.is_empty() {
            path.push('&');
            path.push_str(&key);
        }
        path
    }

    /// A game the server cannot filter by was chosen: it has no such tables.
    pub fn unanswerable(&self) -> bool {
        self.filter
            .game_types
            .first()
            .is_some_and(|game| !matches!(game, GameType::TexasHoldem | GameType::Omaha))
    }
}

/// One block of the listing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ListingPage {
    pub rows: Vec<LobbyTable>,
    pub total: usize,
}

/// Read a listing answer (`{tables, pagination{total, hasMore}}`; a bare
/// array on older servers). Club rows are left out.
fn parse_listing(listing: &Value) -> ListingPage {
    let entries = listing
        .as_array()
        .or_else(|| listing.get("tables").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    let mut rows: Vec<LobbyTable> = Vec::new();
    for entry in &entries {
        // Club games are never listed publicly; should a row carry `clubId`
        // all the same, it stays out of the lobby.
        if members_only(entry) {
            if let Some(id) = entry.get("id").or_else(|| entry.get("tableId")).and_then(Value::as_str) {
                note_club_table(id);
            }
            continue;
        }
        if let Some(table) = table_from_listing(entry) {
            if !rows.iter().any(|known| known.room.id == table.room.id) {
                rows.push(table);
            }
        }
    }
    let total = listing
        .get("pagination")
        .and_then(|pagination| pagination.get("total"))
        .and_then(Value::as_u64)
        .map(|total| total as usize)
        .unwrap_or(rows.len());
    ListingPage { rows, total }
}

/// One block of the public listing, filtered and ordered by the server: a
/// single request.
///
/// `Ok(None)` when the endpoint does not exist (old backend).
async fn fetch_page(query: &ListingQuery, limit: usize, offset: usize) -> Result<Option<ListingPage>, PokerError> {
    if !LISTING_AVAILABLE.with(Cell::get) {
        return Ok(None);
    }
    if query.unanswerable() {
        return Ok(Some(ListingPage::default()));
    }
    match api::get::<Value>(&query.path(limit, offset), Auth::None).await {
        Ok(listing) => Ok(Some(parse_listing(&listing))),
        Err(error) => {
            if api::error_code(&error).as_deref() == Some("INVALID_LOBBY_QUERY") {
                let field = api::error_field(&error).unwrap_or_else(|| "filter".to_string());
                return Err(PokerError::GameError(format!(
                    "The server did not accept the table filters (\"{}\"). Reset the filters and try again.",
                    field
                )));
            }
            match error {
                // The server answered that it has no listing: an old backend.
                PokerError::GameError(message) if !note_rate_limit(&message) && says_not_found(&message) => {
                    LISTING_AVAILABLE.with(|flag| flag.set(false));
                    Ok(None)
                }
                error => Err(error),
            }
        }
    }
}

/// Put a block read from the server into the rows held: rows
/// `offset..offset + limit` are replaced by `block`, a table appears once,
/// and nothing is kept beyond `total`.
pub fn merge_rows(held: &[LobbyTable], block: Vec<LobbyTable>, offset: usize, limit: usize, total: usize) -> Vec<LobbyTable> {
    let in_block = |table: &LobbyTable| block.iter().any(|row| row.room.id == table.room.id);
    let offset = offset.min(held.len());
    let mut merged: Vec<LobbyTable> = held[..offset].iter().filter(|table| !in_block(table)).cloned().collect();
    let after: Vec<LobbyTable> = held
        .iter()
        .skip(offset + limit)
        .filter(|table| !in_block(table))
        .cloned()
        .collect();
    // A short block is the end of the list: nothing held comes after it.
    let ended = block.len() < limit;
    merged.extend(block);
    if !ended {
        merged.extend(after);
    }
    merged.truncate(total);
    merged
}

/// The list the page works with: remembered tables first (with what the
/// listing rows add), then the listing rows that are not remembered.
pub fn combine(mine: &[LobbyTable], rows: &[LobbyTable]) -> Vec<LobbyTable> {
    let mut tables: Vec<LobbyTable> = mine
        .iter()
        .map(|table| match rows.iter().find(|row| row.room.id == table.room.id) {
            Some(row) if table.players_known => LobbyTable {
                listed: true,
                created_ms: row.created_ms,
                avg_pot: row.avg_pot,
                hands_per_hour: row.hands_per_hour,
                waiting: row.waiting,
                available: row.available,
                ..table.clone()
            },
            Some(row) => LobbyTable { remembered: true, ..row.clone() },
            None => LobbyTable { listed: false, ..table.clone() },
        })
        .collect();
    tables.extend(
        rows.iter()
            .filter(|row| !mine.iter().any(|table| table.room.id == row.room.id))
            .cloned(),
    );
    tables
}

/// The table list: one block of the public listing plus the tables this
/// browser remembers. Fails only when the server could not be reached at all.
pub async fn load_lobby(request: LobbyRequest) -> Result<LobbySnapshot, PokerError> {
    // Remembered ids are kept most-recent-first by `remember_table`.
    let known = table_service::known_table_ids();
    let page = fetch_page(&request.query, request.limit, request.offset).await?;
    let public_listing = page.is_some();
    let ListingPage { rows: listed, total } = page.unwrap_or_default();
    let previous = |id: &str| request.previous.iter().find(|table| table.room.id == id);

    if !public_listing && known.is_empty() {
        return if table_service::server_reachable().await {
            Ok(LobbySnapshot { query_key: request.query.key(), full: true, ..LobbySnapshot::default() })
        } else {
            Err(PokerError::NetworkError(
                "The poker server did not answer".to_string(),
            ))
        };
    }

    // Detail lookups. A full load (or a server without a listing) asks about
    // every remembered table. In between, only about those where the player
    // sits, those not looked up yet, and those whose seat count moved.
    let full = request.full || !public_listing;
    let mut detail_ids: Vec<String> = known
        .iter()
        .filter(|id| {
            if full {
                return true;
            }
            let Some(before) = previous(id).filter(|table| table.players_known) else { return true };
            let moved = listed
                .iter()
                .find(|row| &row.room.id == *id)
                .is_some_and(|row| row.room.current_players != before.room.current_players);
            moved || before.seat_of(&request.my_id).is_some()
        })
        .cloned()
        .collect();
    if full {
        // ...plus a few of the busiest other tables on screen, so the lobby
        // can show who is playing (and notice a seat taken elsewhere).
        let mut busiest: Vec<&LobbyTable> = listed
            .iter()
            .filter(|table| table.room.current_players > 0 && !known.contains(&table.room.id))
            .collect();
        busiest.sort_by(|a, b| b.room.current_players.cmp(&a.room.current_players));
        detail_ids.extend(busiest.iter().take(EXTRA_DETAIL_LOOKUPS).map(|table| table.room.id.clone()));
        // Rows published before the listing carried `bettingStructure` report
        // it as null; the table itself knows. A few, remembered after.
        let unlabelled: Vec<String> = listed
            .iter()
            .filter(|table| table.betting.is_none() && !detail_ids.contains(&table.room.id))
            .take(BETTING_LOOKUPS)
            .map(|table| table.room.id.clone())
            .collect();
        detail_ids.extend(unlabelled);
    }
    let results = join_all(detail_ids.iter().map(|id| fetch_table(id))).await;

    let mut details: Vec<LobbyTable> = Vec::new();
    let mut stale: Vec<StaleTable> = Vec::new();
    let mut answered = public_listing;
    let mut last_error = None;
    for (id, result) in detail_ids.iter().zip(results) {
        let is_listed = listed.iter().any(|table| &table.room.id == id);
        match result {
            Ok(Some(table)) => {
                answered = true;
                details.push(table);
            }
            Ok(None) => {
                answered = true;
                if is_club_table(id) {
                    // A club table this browser remembered (opened from the
                    // club): not a lobby table and not a missing one.
                    table_service::forget_table(id);
                } else if !is_listed {
                    stale.push(StaleTable {
                        id: id.clone(),
                        gone: true,
                        reason: "This table no longer exists on the server".to_string(),
                    });
                }
            }
            Err(error) => {
                let reason = error_text(error);
                // A rate-limited lookup says nothing about the table.
                if note_rate_limit(&reason) {
                    answered = true;
                    continue;
                }
                if !is_listed && previous(id).is_none() {
                    stale.push(StaleTable {
                        id: id.clone(),
                        gone: false,
                        reason: reason.clone(),
                    });
                }
                last_error = Some(reason);
            }
        }
    }
    if let Some(reason) = last_error {
        if !answered {
            return Err(PokerError::NetworkError(reason));
        }
    }

    // Remembered tables, in remembered order: what was just looked up, else
    // what was known before, else the listing row.
    let gone = |id: &str| stale.iter().any(|table| table.id == id && table.gone);
    let mut mine: Vec<LobbyTable> = Vec::new();
    for id in known.iter().filter(|id| !is_club_table(id)) {
        let found = details
            .iter()
            .find(|table| &table.room.id == id)
            .or_else(|| if gone(id) { None } else { previous(id) })
            .or_else(|| listed.iter().find(|table| &table.room.id == id));
        if let Some(table) = found {
            mine.push(LobbyTable { remembered: true, ..table.clone() });
        }
    }
    // The rows of the block, with the players where they are known.
    let rows: Vec<LobbyTable> = listed
        .into_iter()
        .map(|row| {
            let detail = details.iter().find(|table| table.room.id == row.room.id).or_else(|| {
                // Carried over while the seat count stands.
                previous(&row.room.id)
                    .filter(|table| table.players_known && table.room.current_players == row.room.current_players)
            });
            match detail {
                Some(detail) => LobbyTable {
                    listed: true,
                    remembered: false,
                    created_ms: row.created_ms,
                    avg_pot: row.avg_pot,
                    hands_per_hour: row.hands_per_hour,
                    waiting: row.waiting,
                    available: row.available,
                    ..detail.clone()
                },
                None => row,
            }
        })
        .collect();

    Ok(LobbySnapshot {
        query_key: request.query.key(),
        offset: request.offset,
        limit: request.limit,
        full,
        rows,
        total,
        mine,
        stale,
        public_listing,
    })
}

thread_local! {
    /// Ids of tables known to belong to a club (see `fetch_table`).
    static CLUB_TABLES: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// A table of a club (`clubId`) or of a community game (`communityId`):
/// only its members can read it and it is never part of the public lobby.
pub fn members_only(table: &Value) -> bool {
    ["clubId", "communityId"].iter().any(|key| table.get(*key).and_then(Value::as_str).is_some_and(|owner| !owner.is_empty()))
}

/// Record that a table belongs to a club, so the public lobby leaves it out.
pub fn note_club_table(table_id: &str) {
    CLUB_TABLES.with(|tables| tables.borrow_mut().insert(table_id.to_string()));
}

pub fn is_club_table(table_id: &str) -> bool {
    CLUB_TABLES.with(|tables| tables.borrow().contains(table_id))
}

/// Create a table (`POST /api/tables`) with the chosen betting structure
/// (`no_limit` or `pot_limit`). A public or password table is remembered in
/// this browser; with `club_id` it becomes a club table instead: members
/// only, no password (the server refuses one), reached from the club's page.
pub async fn create_table(
    config: &RoomConfig,
    betting: &str,
    club_id: Option<&str>,
) -> Result<GameRoom, PokerError> {
    let mut body = json!({
        "name": config.name.trim(),
        "gameType": game_type_to_wire(&config.game_type),
        "bettingStructure": betting,
        "gameFormat": "cash",
        "maxPlayers": config.max_players,
        "minBuyIn": config.min_buy_in,
        "maxBuyIn": config.max_buy_in,
        "smallBlind": config.small_blind,
        "bigBlind": config.big_blind,
        "ante": 0,
        "timeBank": 30,
        "isPrivate": config.is_private,
    });
    match club_id {
        Some(club_id) => {
            // The server sets private visibility itself.
            body.as_object_mut().map(|body| body.remove("isPrivate"));
            body["clubId"] = json!(club_id);
        }
        None => {
            if let Some(password) = config.password.as_ref().filter(|password| !password.is_empty()) {
                body["password"] = json!(password);
            }
        }
    }
    let created: Value = api::post("/api/tables", &body, Auth::Bearer).await?;
    let table_id = created
        .get("tableId")
        .and_then(Value::as_str)
        .ok_or_else(|| PokerError::GameError("The server did not return a table id".to_string()))?
        .to_string();
    if club_id.is_some() {
        note_club_table(&table_id);
    } else {
        table_service::remember_table(&table_id);
    }
    BETTING.with(|cache| cache.borrow_mut().insert(table_id.clone(), betting.to_string()));
    Ok(GameRoom {
        id: table_id,
        name: config.name.trim().to_string(),
        game_type: config.game_type.clone(),
        current_players: 0,
        max_players: config.max_players,
        small_blind: config.small_blind,
        big_blind: config.big_blind,
        min_buy_in: config.min_buy_in,
        max_buy_in: config.max_buy_in,
        is_private: config.is_private,
        is_active: false,
        created_at: chrono::Utc::now(),
    })
}

/// The text for a refused `POST /api/tables/{id}/close`.
fn close_refusal(message: &str) -> String {
    let lower = message.to_lowercase();
    if lower.contains("empty cash table") {
        "Someone is seated or a hand is being settled: a table can be closed once everyone has left.".to_string()
    } else if lower.contains("manager required") {
        "Only a manager or the owner of the club can close its tables.".to_string()
    } else if says_not_found(message) {
        "It is already closed, or you are no longer a member of the club.".to_string()
    } else {
        message.to_string()
    }
}

/// Close an empty club cash table (`POST /api/tables/{id}/close`, managers
/// and owners of the club). 409 while anyone is seated, 403 for other
/// members, 404 once closed and for everyone outside the club.
pub async fn close_club_table(table_id: &str) -> Result<(), String> {
    match api::post::<Value, Value>(&format!("/api/tables/{}/close", table_id), &json!({}), Auth::Bearer).await {
        Ok(_) => {
            table_service::forget_table(table_id);
            Ok(())
        }
        Err(error) => {
            let reason = error_text(error);
            note_rate_limit(&reason);
            Err(close_refusal(&reason))
        }
    }
}

/// `no_limit` -> `No-limit`.
pub fn betting_name(betting: &str) -> &'static str {
    match betting {
        "pot_limit" => "Pot-limit",
        "limit" | "fixed_limit" => "Fixed-limit",
        _ => "No-limit",
    }
}

/// Sit down at a table from the lobby, sending the table password. Used for
/// private tables, whose password the game page does not ask for.
///
/// One call is one press of the button and sends at most ONE join, through
/// `seat_reconcile::join` (the only place that posts a cash join). An
/// answer that is not definite is settled there by reading the seat, the
/// table and the wallet; nothing is sent again and no result is guessed
/// from a message's wording.
pub async fn join_with_password(table_id: &str, buy_in: i64, password: &str) -> crate::services::seat_reconcile::JoinEnd {
    crate::services::seat_reconcile::join(table_id, buy_in, Some(password)).await
}

/// What the lobby says about a join or leave that has no definite result.
pub fn unresolved_words(pending: &crate::services::seat_reconcile::Pending) -> String {
    use crate::services::seat_reconcile::Kind;
    match pending.kind {
        Kind::Join => format!("Your buy-in of {} chips here has no confirmed result yet. No new buy-in can be started until the server's record is clear.", format_chips(pending.amount)),
        Kind::Leave => "Leaving this table has not been confirmed yet. Do not count on the chips being back until it is.".to_string(),
    }
}

/// A reconciliation result in the player's words: `(settled, text)`.
pub fn verdict_words(verdict: &crate::services::seat_reconcile::Verdict, table: &str) -> (bool, String) {
    use crate::services::seat_reconcile::Verdict;
    match verdict {
        Verdict::Seated { stack, .. } => (true, format!("You have a seat at {} with {} chips. Open the table; no new buy-in is needed.", table, format_chips(*stack))),
        Verdict::NotSeated => (true, format!("You have no seat at {} and no chips are held for one. Nothing is owed either way.", table)),
        Verdict::Unresolved { facts, why } => (false, format!("Still not confirmed for {}. {} {} No buy-in was sent again.", table, why, facts.text())),
    }
}

/// The message inside a backend error, without the error-kind prefix.
pub fn error_text(error: PokerError) -> String {
    if let Some(text) = coded_refusal(&error) {
        return text;
    }
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message) => message,
        other => other.to_string(),
    }
}

/// Re-render when the launch status changes (a feature switch, a freeze,
/// maintenance starting or ending). Keep the listener for as long as the
/// page lives.
pub fn on_launch_status(callback: yew::Callback<()>) -> Option<gloo_events::EventListener> {
    let window = web_sys::window()?;
    Some(gloo_events::EventListener::new(&window, crate::services::status_service::STATUS_EVENT, move |_| callback.emit(())))
}

/// Why a new cash table cannot be created right now, if it cannot.
pub fn new_table_blocked() -> Option<&'static str> {
    crate::services::status_service::feature_blocked(crate::services::status_service::Feature::NewTables)
}

/// Why a tournament cannot be created right now, if it cannot.
pub fn tournaments_blocked() -> Option<&'static str> {
    crate::services::status_service::feature_blocked(crate::services::status_service::Feature::Tournaments)
}

/// Why a tournament cannot be entered right now (registering reserves the
/// buy-in; the waiting list does so when a place opens): the tournament
/// switch or maintenance first, then the chip freeze.
pub fn tournament_entry_blocked() -> Option<&'static str> {
    tournaments_blocked().or_else(crate::services::status_service::funding_blocked)
}

/// Codes that read the same wherever they come up in the lobby pages
/// (joining, creating, registering). `None` for any other code.
pub fn coded_text(code: &str) -> Option<&'static str> {
    match code {
        "SEAT_HELD" => Some("The free seat is held for a player on the waitlist. Join the waitlist to get your turn; no chips were taken."),
        "TOURNAMENT_FORBIDDEN" => Some("Only the organiser can do that."),
        "INVALID_CLUB_INPUT" => Some("The club was not recognised. Open the club again and start from there."),
        "PAYLOAD_TOO_LARGE" => Some("That is more than the server takes in one request. Shorten it and try again."),
        _ => crate::services::status_service::explain(code),
    }
}

/// The sentence for a refusal whose code has one (see `coded_text`). A
/// launch code also makes the launch status be read again; nothing is
/// retried. Ask right after the call failed.
pub fn coded_refusal(error: &PokerError) -> Option<String> {
    let code = api::error_code(error)?;
    let text = coded_text(&code)?;
    let _ = crate::services::status_service::rejected(&code);
    Some(text.to_string())
}

/// Pull a table id out of what a player pasted: a bare id or a `/game/<id>`
/// invite link. `None` when it is not shaped like a table id.
pub fn parse_table_reference(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let without_query = trimmed.split(['?', '#']).next().unwrap_or_default();
    let candidate = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim();
    uuid::Uuid::parse_str(candidate)
        .ok()
        .map(|id| id.hyphenated().to_string())
}

/// Shareable link that opens the table in this client.
pub fn invite_link(table_id: &str) -> String {
    let origin = web_sys::window()
        .and_then(|window| window.location().origin().ok())
        .unwrap_or_default();
    format!("{}/game/{}", origin, table_id)
}

// ---------------------------------------------------------------------------
// Sorting and filtering
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum RoomSort {
    /// The order tables were last created or joined from this browser.
    #[default]
    Recent,
    MostPlayers,
    StakesLowHigh,
    StakesHighLow,
}

impl RoomSort {
    pub const ALL: [RoomSort; 4] = [
        RoomSort::Recent,
        RoomSort::MostPlayers,
        RoomSort::StakesLowHigh,
        RoomSort::StakesHighLow,
    ];

    pub fn key(self) -> &'static str {
        match self {
            RoomSort::Recent => "recent",
            RoomSort::MostPlayers => "players",
            RoomSort::StakesLowHigh => "stakes_asc",
            RoomSort::StakesHighLow => "stakes_desc",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RoomSort::Recent => "Recent first",
            RoomSort::MostPlayers => "Most players",
            RoomSort::StakesLowHigh => "Stakes: low to high",
            RoomSort::StakesHighLow => "Stakes: high to low",
        }
    }

    pub fn from_key(key: &str) -> RoomSort {
        Self::ALL
            .into_iter()
            .find(|sort| sort.key() == key)
            .unwrap_or_default()
    }

    /// The server's `sort` value; `None` is its default order (newest first).
    pub fn wire(self) -> Option<&'static str> {
        match self {
            RoomSort::Recent => None,
            RoomSort::MostPlayers => Some("players_desc"),
            RoomSort::StakesLowHigh => Some("stakes_asc"),
            RoomSort::StakesHighLow => Some("stakes_desc"),
        }
    }
}

pub fn saved_sort() -> RoomSort {
    LocalStorage::get::<RoomSort>(SORT_KEY).unwrap_or_default()
}

pub fn save_sort(sort: RoomSort) {
    let _ = LocalStorage::set(SORT_KEY, sort);
}

/// The default view: live tables (someone is seated), any game, any stakes.
pub fn default_filter() -> RoomFilter {
    RoomFilter {
        min_stakes: None,
        max_stakes: None,
        max_players_filter: None,
        game_types: Vec::new(),
        show_full_rooms: true,
        show_empty_rooms: false,
    }
}

pub fn saved_filter() -> RoomFilter {
    LocalStorage::get::<RoomFilter>(FILTER_KEY).unwrap_or_else(|_| default_filter())
}

pub fn save_filter(filter: &RoomFilter) {
    if *filter == default_filter() {
        LocalStorage::delete(FILTER_KEY);
    } else {
        let _ = LocalStorage::set(FILTER_KEY, filter);
    }
}

/// Table-size buckets used by the "Table size" filter, stored in
/// `RoomFilter::max_players_filter` as the bucket's upper bound.
pub fn size_bucket(max_players: u8) -> u8 {
    match max_players {
        0..=2 => 2,
        3..=6 => 6,
        _ => 10,
    }
}

/// The one filter the server does not have: the table size, applied in the
/// browser to the rows that are loaded.
pub fn size_matches(table: &LobbyTable, filter: &RoomFilter) -> bool {
    filter
        .max_players_filter
        .is_none_or(|bucket| size_bucket(table.room.max_players) == bucket)
}

/// The server's filters, repeated in the browser for a table the listing
/// did not send (a remembered table: private, or outside the loaded pages).
/// In the live view an empty table still shows for ten minutes after its
/// last activity, so a table just created or just left does not vanish.
pub fn matches_filter(table: &LobbyTable, query: &ListingQuery, now_ms: f64) -> bool {
    let room = &table.room;
    let filter = &query.filter;
    if !filter.game_types.is_empty() && !filter.game_types.contains(&room.game_type) {
        return false;
    }
    let (min, max) = match (filter.min_stakes, filter.max_stakes) {
        (Some(min), Some(max)) if min > max => (Some(max), Some(min)),
        range => range,
    };
    if min.is_some_and(|min| room.big_blind < min) || max.is_some_and(|max| room.big_blind > max) {
        return false;
    }
    if !size_matches(table, filter) {
        return false;
    }
    let search = query.search_text();
    if !search.is_empty() && !room.name.to_lowercase().contains(&search) {
        return false;
    }
    if room.current_players == 0 && !filter.show_empty_rooms {
        let last = table.last_activity_ms.or(table.created_ms);
        if !last.is_some_and(|last| now_ms - last < EMPTY_GRACE_MS) {
            return false;
        }
    }
    if !filter.show_full_rooms && (table.is_full() || table.seats_held()) {
        return false;
    }
    true
}

/// The lobby's groups: (tables the player visited and is not seated at,
/// other public tables). A visited table shows when the server sent it for
/// these filters or when it passes them here; the rest are the listing rows
/// in the server's order. Tables the player is seated at are shown apart,
/// whatever the filters say.
pub fn visible_tables(
    tables: &[LobbyTable],
    query: &ListingQuery,
    my_id: &str,
    now_ms: f64,
) -> (Vec<LobbyTable>, Vec<LobbyTable>) {
    let mut visited = Vec::new();
    let mut others = Vec::new();
    for table in tables.iter().filter(|table| table.seat_of(my_id).is_none()) {
        if table.remembered {
            let shown = if table.listed { size_matches(table, &query.filter) } else { matches_filter(table, query, now_ms) };
            if shown {
                visited.push(table.clone());
            }
        } else if size_matches(table, &query.filter) {
            others.push(table.clone());
        }
    }
    (visited, others)
}

/// Outcome of looking for a table to quick-join.
#[derive(Debug, Clone, PartialEq)]
pub enum QuickJoin {
    Table(String),
    Unavailable(String),
}

/// Pick a table to sit at: one with a free seat that the bankroll can afford,
/// preferring tables where opponents are already waiting (fullest first), then
/// the most recently visited.
pub fn pick_quick_join(
    all: &[LobbyTable],
    visible: &[LobbyTable],
    my_id: &str,
    bankroll: i64,
) -> QuickJoin {
    if all.is_empty() {
        return QuickJoin::Unavailable(
            "There are no tables yet. Create a table, or paste a table ID or invite link from another player."
                .to_string(),
        );
    }
    if visible.is_empty() {
        return QuickJoin::Unavailable(
            "Your filters hide every table. Reset the filters and try again.".to_string(),
        );
    }

    let open: Vec<&LobbyTable> = visible
        .iter()
        .filter(|table| {
            // Private tables need their password, so they are never picked.
            !table.is_full() && !table.seats_held() && !table.room.is_private && table.seat_of(my_id).is_none()
        })
        .collect();
    if open.is_empty() {
        let seated_everywhere = visible.iter().all(|table| table.seat_of(my_id).is_some());
        return QuickJoin::Unavailable(if seated_everywhere {
            "You already have a seat at every table shown. Use \"Return to table\" on a card, or create a new table."
                .to_string()
        } else if visible.len() == 1 {
            "The only table shown is full or private. Create a new table or try again when a seat opens.".to_string()
        } else {
            format!(
                "All {} tables shown are full, private, or already have you seated. Create a new table or try again when a seat opens.",
                visible.len()
            )
        });
    }

    let affordable: Vec<&LobbyTable> = open
        .iter()
        .copied()
        .filter(|table| table.room.min_buy_in <= bankroll)
        .collect();
    if affordable.is_empty() {
        let cheapest = open
            .iter()
            .map(|table| table.room.min_buy_in)
            .min()
            .unwrap_or_default();
        return QuickJoin::Unavailable(format!(
            "Your bankroll of {} chips is below the smallest buy-in among the open tables ({} chips).",
            format_chips(bankroll),
            format_chips(cheapest)
        ));
    }

    // `max_by_key` returns the last maximum, so walk in reverse to keep the
    // most recent table on ties.
    affordable
        .iter()
        .rev()
        .max_by_key(|table| table.room.current_players)
        .map(|table| QuickJoin::Table(table.room.id.clone()))
        .unwrap_or_else(|| QuickJoin::Unavailable("No table is available.".to_string()))
}

// ---------------------------------------------------------------------------
// Players seen at tables, and local favourites
// ---------------------------------------------------------------------------

/// Where a player is sitting.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSeat {
    pub table_id: String,
    pub table_name: String,
    pub chips: i64,
    pub seat: i64,
    pub stakes: String,
}

/// A player seen at one or more of the tables in the lobby list.
#[derive(Debug, Clone, PartialEq)]
pub struct SeenPlayer {
    pub id: String,
    pub username: String,
    pub seats: Vec<PlayerSeat>,
}

/// Everyone seated at the given tables, one entry per player, by username.
pub fn players_at_tables(tables: &[LobbyTable]) -> Vec<SeenPlayer> {
    let mut seen: Vec<SeenPlayer> = Vec::new();
    for table in tables {
        for player in &table.players {
            let seat = PlayerSeat {
                table_id: table.room.id.clone(),
                table_name: table.room.name.clone(),
                chips: player.chips,
                seat: player.seat,
                stakes: format_stakes(table.room.small_blind, table.room.big_blind),
            };
            match seen.iter_mut().find(|entry| entry.id == player.id) {
                Some(entry) => entry.seats.push(seat),
                None => seen.push(SeenPlayer {
                    id: player.id.clone(),
                    username: player.username.clone(),
                    seats: vec![seat],
                }),
            }
        }
    }
    seen.sort_by_key(|player| player.username.to_lowercase());
    seen
}

// ---------------------------------------------------------------------------
// Friends (`/api/friends/*`)
// ---------------------------------------------------------------------------

/// A friend, or the sender of an incoming friend request.
#[derive(Debug, Clone, PartialEq)]
pub struct Friend {
    /// Id of the friendship/request row; accept, reject and remove use it.
    pub friendship_id: i64,
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub is_online: bool,
}

/// A friend request the signed-in player has sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SentRequest {
    pub user_id: String,
    pub username: String,
    /// The server's id for the request, needed to withdraw it. Absent for
    /// requests only remembered by this browser.
    #[serde(default)]
    pub friendship_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SocialSnapshot {
    pub friends: Vec<Friend>,
    /// Requests other players have sent to the signed-in player.
    pub incoming: Vec<Friend>,
    /// Requests the signed-in player has sent, when the server lists them.
    pub sent: Option<Vec<SentRequest>>,
}

fn friend_from(entry: &Value) -> Option<Friend> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_string);
    let username = text("username").or_else(|| text("displayName"))?;
    let user_id = text("userId").or_else(|| text("playerId"))?;
    // The list carries the public display name itself (the username when
    // the player has none or keeps the profile private).
    let display_name = text("displayName")
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| username.clone());
    Some(Friend {
        friendship_id: entry
            .get("friendshipId")
            .or_else(|| entry.get("id"))
            .and_then(Value::as_i64)?,
        user_id,
        display_name,
        username,
        is_online: entry.get("isOnline").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn friends_in(data: &Value, key: &str) -> Vec<Friend> {
    data.get(key)
        .and_then(Value::as_array)
        .or_else(|| data.as_array())
        .map(|entries| entries.iter().filter_map(friend_from).collect())
        .unwrap_or_default()
}

/// Friends and incoming requests. `Ok(None)` when the server has no friends
/// API (old backend): the caller falls back to browser-only favourites.
pub async fn load_social() -> Result<Option<SocialSnapshot>, PokerError> {
    let friends: Value = match api::get("/api/friends", Auth::Bearer).await {
        Ok(data) => data,
        Err(PokerError::GameError(message)) if says_not_found(&message) => return Ok(None),
        Err(error) => return Err(error),
    };
    let requests: Value = api::get("/api/friends/requests", Auth::Bearer).await?;
    let mut friends = friends_in(&friends, "friends");
    friends.sort_by_key(|friend| (!friend.is_online, friend.display_name.to_lowercase()));
    // Older deployments have no listing of sent requests.
    let sent = match api::get::<Value>("/api/friends/requests/sent", Auth::Bearer).await {
        Ok(sent) => Some(
            friends_in(&sent, "requests")
                .into_iter()
                .map(|request| SentRequest {
                    user_id: request.user_id,
                    username: request.username,
                    friendship_id: Some(request.friendship_id),
                })
                .collect(),
        ),
        Err(_) => None,
    };
    Ok(Some(SocialSnapshot {
        friends,
        incoming: friends_in(&requests, "requests"),
        sent,
    }))
}

/// How a friends call ended when it did not fail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SocialOutcome {
    /// Done as asked.
    Done,
    /// A pending request was withdrawn (`data.outcome` = `withdrawn`).
    Withdrawn,
    /// An accepted friendship was ended (`data.outcome` = `removed`).
    Removed,
    /// 409 `FRIENDSHIP_CONFLICT`: a request is already pending in either
    /// direction, or the two are friends. The friends list says which.
    AlreadyLinked,
    /// 404 `FRIEND_REQUEST_NOT_FOUND`: the request or friendship is no
    /// longer there (answered, withdrawn or removed meanwhile).
    AlreadyGone,
}

/// What a refused friends call means, from the server's `error.code` and,
/// for answers without one, its message. `Ok` for refusals that only say
/// the lists on screen are out of date; `Err` with the text to show.
fn friend_refusal(code: Option<&str>, message: &str) -> Result<SocialOutcome, String> {
    let lower = message.to_lowercase();
    match code {
        Some("FRIENDSHIP_CONFLICT") => Ok(SocialOutcome::AlreadyLinked),
        Some("FRIEND_REQUEST_NOT_FOUND") => Ok(SocialOutcome::AlreadyGone),
        Some("PLAYER_BLOCKED") => {
            Err("Friend requests between you and this player are blocked.".to_string())
        }
        Some("INVALID_FRIEND") => Err("You cannot send a friend request to yourself.".to_string()),
        Some("PLAYER_NOT_FOUND") => Err("This player's account no longer exists.".to_string()),
        Some("INVALID_INPUT") => Err("The server did not recognise that player. Reload the page and try again.".to_string()),
        Some(_) => Err(message.to_string()),
        // A server that sends no code at all (before release 5A.1).
        None if lower.contains("already exists") || lower.contains("already friends") => {
            Ok(SocialOutcome::AlreadyLinked)
        }
        None if lower.contains("friend request not found") => Ok(SocialOutcome::AlreadyGone),
        None => Err(message.to_string()),
    }
}

fn friend_failure(error: PokerError) -> Result<SocialOutcome, String> {
    let code = api::error_code(&error);
    friend_refusal(code.as_deref(), &error_text(error))
}

/// The text for a refused block or unblock, from `error.code`.
fn block_refusal(code: Option<&str>, message: &str) -> String {
    match code {
        Some("PLAYER_NOT_FOUND") => "This player's account no longer exists.".to_string(),
        Some("INVALID_PLAYER") => "You cannot block yourself.".to_string(),
        Some("INVALID_BLOCK_REASON") => "The server did not accept the reason given for the block.".to_string(),
        _ => message.to_string(),
    }
}

/// Ask a player to be friends.
pub async fn send_friend_request(user_id: &str) -> Result<SocialOutcome, String> {
    let result: Result<Value, PokerError> = api::post(
        "/api/friends/request",
        &json!({ "receiverId": user_id }),
        Auth::Bearer,
    )
    .await;
    match result {
        Ok(_) => Ok(SocialOutcome::Done),
        Err(error) => friend_failure(error),
    }
}

async fn answer_friend_request(friendship_id: i64, answer: &str) -> Result<SocialOutcome, String> {
    match api::post::<Value, Value>(
        &format!("/api/friends/{}/{}", friendship_id, answer),
        &json!({}),
        Auth::Bearer,
    )
    .await
    {
        Ok(_) => Ok(SocialOutcome::Done),
        Err(error) => friend_failure(error),
    }
}

pub async fn accept_friend_request(friendship_id: i64) -> Result<SocialOutcome, String> {
    answer_friend_request(friendship_id, "accept").await
}

pub async fn reject_friend_request(friendship_id: i64) -> Result<SocialOutcome, String> {
    answer_friend_request(friendship_id, "reject").await
}

/// What `DELETE /api/friends/:id` did, from `data.outcome` (`withdrawn` for
/// a pending request, `removed` for a friendship). A server that does not
/// say is taken to have done what was asked (`assumed`).
fn deletion_outcome(data: &Value, assumed: SocialOutcome) -> SocialOutcome {
    match data.get("outcome").and_then(Value::as_str) {
        Some("withdrawn") => SocialOutcome::Withdrawn,
        Some("removed") => SocialOutcome::Removed,
        _ => assumed,
    }
}

async fn delete_friendship(id: &str, assumed: SocialOutcome) -> Result<SocialOutcome, String> {
    match api::delete::<Value>(&format!("/api/friends/{}", id), Auth::Bearer).await {
        Ok(data) => Ok(deletion_outcome(&data, assumed)),
        Err(error) => friend_failure(error),
    }
}

/// `DELETE /api/friends/:friendshipId` by the sender of a pending request.
/// `Removed` when the request had been accepted meanwhile.
pub async fn withdraw_friend_request(friendship_id: i64) -> Result<SocialOutcome, String> {
    delete_friendship(&friendship_id.to_string(), SocialOutcome::Withdrawn).await
}

/// `DELETE /api/friends/:userId` (the friend's player id).
pub async fn remove_friend(user_id: &str) -> Result<SocialOutcome, String> {
    delete_friendship(user_id, SocialOutcome::Removed).await
}

/// A player the signed-in player has blocked.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockedPlayer {
    pub user_id: String,
    pub username: String,
}

/// `GET /api/blocks`. `None` when the server has no block list.
pub async fn load_blocked() -> Option<Vec<BlockedPlayer>> {
    let data: Value = api::get("/api/blocks", Auth::Bearer).await.ok()?;
    Some(
        data.get("blocks")?
            .as_array()?
            .iter()
            .filter_map(|entry| {
                Some(BlockedPlayer {
                    user_id: entry.get("blockedId")?.as_str()?.to_string(),
                    username: entry
                        .get("username")
                        .and_then(Value::as_str)
                        .unwrap_or("Blocked player")
                        .to_string(),
                })
            })
            .collect(),
    )
}

/// `POST /api/blocks`. The server also drops any friendship or pending
/// request between the two players and hides them from each other's search.
pub async fn block_player(user_id: &str) -> Result<SocialOutcome, String> {
    api::post::<Value, Value>("/api/blocks", &json!({ "blockedId": user_id }), Auth::Bearer)
        .await
        .map(|_| SocialOutcome::Done)
        .map_err(|error| {
            let code = api::error_code(&error);
            block_refusal(code.as_deref(), &error_text(error))
        })
}

/// `DELETE /api/blocks/:playerId`.
pub async fn unblock_player(user_id: &str) -> Result<SocialOutcome, String> {
    match api::delete::<Value>(&format!("/api/blocks/{}", user_id), Auth::Bearer).await {
        Ok(_) => Ok(SocialOutcome::Done),
        Err(error) => {
            let code = api::error_code(&error);
            match code.as_deref() {
                // Not blocked any more (unblocked from another device): the
                // lists on screen were out of date, which a reload fixes.
                Some("BLOCK_NOT_FOUND") => Ok(SocialOutcome::AlreadyGone),
                code => Err(block_refusal(code, &error_text(error))),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Player search, notes, leaderboard
// ---------------------------------------------------------------------------

/// Shortest text `/api/players/search` accepts.
pub const SEARCH_MIN_CHARS: usize = 1;
/// Longest note the server accepts. A longer one is a 400 `NOTE_TOO_LONG`
/// whose `error.limit` repeats the number.
pub const NOTE_MAX_CHARS: usize = 1000;

/// The text for a refused note: `NOTE_TOO_LONG` names the server's limit
/// (`error.limit`, else the one this client knows); anything else is shown
/// as the server worded it.
fn note_refusal(code: Option<&str>, limit: Option<u64>, message: &str) -> String {
    match code {
        Some("NOTE_TOO_LONG") => format!(
            "The note is too long. Notes can be up to {} characters.",
            limit.unwrap_or(NOTE_MAX_CHARS as u64)
        ),
        Some("INVALID_NOTE") => "The server did not accept this note. A note cannot be empty or about yourself.".to_string(),
        Some("PLAYER_NOT_FOUND") => "This player's account no longer exists, so no note can be kept about them.".to_string(),
        _ => message.to_string(),
    }
}

/// The answer says there is no note: `NOTE_NOT_FOUND`, or its message from
/// a server that sends no code.
fn no_note(error: &PokerError) -> bool {
    match api::error_code(error).as_deref() {
        Some(code) => code == "NOTE_NOT_FOUND",
        None => matches!(error, PokerError::GameError(message) if message.contains("Note not found")),
    }
}

/// A player found by username or public display name:
/// `(id, username, display name when it differs)`. The server leaves out
/// the searcher and anyone blocked in either direction.
pub async fn search_players(query: &str) -> Result<Vec<(String, String, Option<String>)>, String> {
    let encoded: String = js_sys::encode_uri_component(query.trim()).into();
    let data: Value = api::get(&format!("/api/players/search?q={}&limit=20", encoded), Auth::Bearer)
        .await
        .map_err(|error| match api::error_code(&error).as_deref() {
            Some("INVALID_SEARCH") => "The server did not accept that search. Use 1 to 50 letters, digits or spaces.".to_string(),
            _ => error_text(error),
        })?;
    Ok(data
        .get("players")
        .and_then(Value::as_array)
        .map(|players| {
            players
                .iter()
                .filter_map(|player| {
                    let username = player.get("username")?.as_str()?.to_string();
                    let display_name = player
                        .get("displayName")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty() && *name != username)
                        .map(str::to_string);
                    let player_id = player.get("playerId")?.as_str()?.to_string();
                    Some((player_id, username, display_name))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The signed-in player's private note about another player
/// (`GET /api/notes/:subjectId`). `Ok(None)`: no note. `Err`: the server has
/// no notes, or could not be asked.
pub async fn fetch_note(subject_id: &str) -> Result<Option<String>, String> {
    match api::get::<Value>(&format!("/api/notes/{}", subject_id), Auth::Bearer).await {
        Ok(note) => Ok(note.get("note").and_then(Value::as_str).map(str::to_string)),
        Err(error) if no_note(&error) => Ok(None),
        Err(error) => Err(error_text(error)),
    }
}

/// Save (create or replace) the note about a player; an empty note deletes it.
pub async fn save_note(subject_id: &str, note: &str) -> Result<(), String> {
    if note.trim().is_empty() {
        return match api::delete::<Value>(&format!("/api/notes/{}", subject_id), Auth::Bearer).await {
            Err(error) if !no_note(&error) => Err(error_text(error)),
            _ => Ok(()),
        };
    }
    api::post::<Value, Value>(
        "/api/notes",
        &json!({ "subjectId": subject_id, "note": note.trim() }),
        Auth::Bearer,
    )
    .await
    .map(|_| ())
    .map_err(|error| {
        let (code, limit) = (api::error_code(&error), api::error_limit(&error));
        note_refusal(code.as_deref(), limit, &error_text(error))
    })
}

/// One row of `/api/leaderboards` (ranked by net winnings, all time).
#[derive(Debug, Clone, PartialEq)]
pub struct LeaderRow {
    pub player_id: String,
    pub name: String,
    pub rank: i64,
    pub hands_played: i64,
    pub winnings: i64,
}

/// The top of the leaderboard. `None` when the server has none.
pub async fn fetch_leaderboard() -> Option<Vec<LeaderRow>> {
    let data: Value = api::get("/api/leaderboards?limit=10", Auth::None).await.ok()?;
    Some(
        data.get("leaderboard")?
            .as_array()?
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let number = |key: &str| row.get(key).and_then(Value::as_f64).map(|n| n as i64);
                Some(LeaderRow {
                    player_id: row.get("playerId")?.as_str()?.to_string(),
                    name: row
                        .get("displayName")
                        .or_else(|| row.get("username"))
                        .and_then(Value::as_str)?
                        .to_string(),
                    rank: number("rank").unwrap_or(index as i64 + 1),
                    hands_played: number("handsPlayed").unwrap_or(0),
                    winnings: number("winnings").unwrap_or(0),
                })
            })
            .collect(),
    )
}

/// Chips won or lost, with a sign: `+1,200`, `-63`, `0`.
pub fn signed_chips(amount: i64) -> String {
    match amount {
        0 => "0".to_string(),
        n if n > 0 => format!("+{}", format_chips(n)),
        n => format!("-{}", format_chips(-n)),
    }
}

fn sent_requests_key(my_id: &str) -> String {
    format!("{}:{}", SENT_REQUESTS_KEY, my_id)
}

pub fn sent_requests(my_id: &str) -> Vec<SentRequest> {
    LocalStorage::get::<Vec<SentRequest>>(sent_requests_key(my_id)).unwrap_or_default()
}

pub fn remember_sent_request(my_id: &str, user_id: &str, username: &str) -> Vec<SentRequest> {
    let mut list = sent_requests(my_id);
    if !list.iter().any(|request| request.user_id == user_id) {
        list.push(SentRequest {
            user_id: user_id.to_string(),
            username: username.to_string(),
            friendship_id: None,
        });
        let _ = LocalStorage::set(sent_requests_key(my_id), &list);
    }
    list
}

pub fn forget_sent_request(my_id: &str, user_id: &str) -> Vec<SentRequest> {
    let mut list = sent_requests(my_id);
    list.retain(|request| request.user_id != user_id);
    let _ = LocalStorage::set(sent_requests_key(my_id), &list);
    list
}

/// Drop remembered requests that have turned into friendships or have been
/// answered by a request coming the other way.
pub fn prune_sent_requests(my_id: &str, social: &SocialSnapshot) -> Vec<SentRequest> {
    let mut list = sent_requests(my_id);
    let before = list.len();
    list.retain(|request| {
        !social
            .friends
            .iter()
            .chain(social.incoming.iter())
            .any(|friend| friend.user_id == request.user_id)
    });
    if list.len() != before {
        let _ = LocalStorage::set(sent_requests_key(my_id), &list);
    }
    list
}

/// Everything the lobby knows about the player's social graph.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SocialView {
    /// `Some(true)`: the server's friends API is in use. `Some(false)`: the
    /// server has none and browser-only favourites stand in. `None`: not known yet.
    pub server: Option<bool>,
    pub friends: Vec<Friend>,
    pub incoming: Vec<Friend>,
    pub sent: Vec<SentRequest>,
    /// The sent list is the server's (otherwise it is kept by this browser).
    pub sent_from_server: bool,
    /// Blocked players; `None` when the server has no block list.
    pub blocked: Option<Vec<BlockedPlayer>>,
    pub favourites: Vec<Favourite>,
    /// Player whose friend action is in flight.
    pub busy: Option<String>,
}

/// How another player relates to the signed-in one.
#[derive(Debug, Clone, PartialEq)]
pub enum Relation {
    Me,
    Friend { friendship_id: i64, is_online: bool },
    /// They have asked to be friends.
    Incoming { friendship_id: i64 },
    /// A request has been sent to them (`friendship_id` when it can be withdrawn).
    Sent { friendship_id: Option<i64> },
    /// The signed-in player has blocked them.
    Blocked,
    Stranger,
    /// Old backend only: in or out of the browser-only favourites.
    Favourite,
    NotFavourite,
    /// Friends have not loaded yet.
    Unknown,
}

impl SocialView {
    pub fn relation(&self, player_id: &str, my_id: &str) -> Relation {
        if player_id == my_id {
            return Relation::Me;
        }
        match self.server {
            None => Relation::Unknown,
            Some(false) => {
                if self.favourites.iter().any(|favourite| favourite.id == player_id) {
                    Relation::Favourite
                } else {
                    Relation::NotFavourite
                }
            }
            Some(true) => {
                if self
                    .blocked
                    .as_ref()
                    .is_some_and(|blocked| blocked.iter().any(|entry| entry.user_id == player_id))
                {
                    return Relation::Blocked;
                }
                if let Some(friend) = self.friends.iter().find(|friend| friend.user_id == player_id) {
                    Relation::Friend {
                        friendship_id: friend.friendship_id,
                        is_online: friend.is_online,
                    }
                } else if let Some(request) =
                    self.incoming.iter().find(|request| request.user_id == player_id)
                {
                    Relation::Incoming {
                        friendship_id: request.friendship_id,
                    }
                } else if let Some(request) =
                    self.sent.iter().find(|request| request.user_id == player_id)
                {
                    Relation::Sent {
                        friendship_id: request.friendship_id,
                    }
                } else {
                    Relation::Stranger
                }
            }
        }
    }

    pub fn is_busy(&self, player_id: &str) -> bool {
        self.busy.as_deref() == Some(player_id)
    }
}

/// Something the player asked to do about another player.
#[derive(Debug, Clone, PartialEq)]
pub enum SocialAction {
    SendRequest { user_id: String, username: String },
    Accept { friendship_id: i64, user_id: String, username: String },
    Decline { friendship_id: i64, user_id: String, username: String },
    RemoveFriend { friendship_id: i64, user_id: String, username: String },
    /// Take back a request the player sent.
    Withdraw { friendship_id: i64, user_id: String, username: String },
    Block { user_id: String, username: String },
    Unblock { user_id: String, username: String },
    /// Old backend only.
    SetFavourite { user_id: String, username: String, on: bool },
}

impl SocialAction {
    pub fn user_id(&self) -> &str {
        match self {
            SocialAction::SendRequest { user_id, .. }
            | SocialAction::Accept { user_id, .. }
            | SocialAction::Decline { user_id, .. }
            | SocialAction::RemoveFriend { user_id, .. }
            | SocialAction::Withdraw { user_id, .. }
            | SocialAction::Block { user_id, .. }
            | SocialAction::Unblock { user_id, .. }
            | SocialAction::SetFavourite { user_id, .. } => user_id,
        }
    }
}

// ---------------------------------------------------------------------------
// Profiles (`/api/profiles/:id`, `/api/players/:id/statistics`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum ProfileInfo {
    /// The player has made their profile public.
    /// `featured_badge_ids`: the badges the player chose to show, in their
    /// order (`featuredBadgeIds`; ids of the public achievement catalog).
    /// `equipped`: the title and frame the player wears (`equippedCosmetics`
    /// ids of the challenge catalog; nothing worn when absent).
    Public {
        display_name: String,
        bio: String,
        featured_badge_ids: Vec<String>,
        equipped: crate::services::challenge_service::Equipped,
    },
    /// The player has no public profile (private, or never set one up).
    Private,
    /// The server has no profiles, or could not be asked.
    Unavailable,
}

/// `featuredBadgeIds` of a public profile: non-empty text ids, in order,
/// without repeats. Absent on servers before player progression.
fn featured_badge_ids(profile: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in profile
        .get("featuredBadgeIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
    {
        if !id.is_empty() && !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

pub async fn fetch_profile(player_id: &str) -> ProfileInfo {
    match api::get::<Value>(&format!("/api/profiles/{}", player_id), Auth::Bearer).await {
        Ok(profile) => {
            // The profile carries what the player wears: record it so no
            // other view asks for it again this session.
            crate::services::challenge_service::note_profile(player_id, &profile);
            ProfileInfo::Public {
            equipped: crate::services::challenge_service::Equipped::from_holder(&profile),
            display_name: profile.get("displayName").and_then(Value::as_str).unwrap_or_default().to_string(),
            bio: profile
                .get("bio")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string(),
            featured_badge_ids: featured_badge_ids(&profile),
            }
        }
        // 404 "Profile unavailable" (private) or "Profile not found" (never set up).
        Err(PokerError::GameError(message))
            if message.to_lowercase().contains("unavailable")
                || message.to_lowercase().contains("profile not found") =>
        {
            ProfileInfo::Private
        }
        Err(_) => ProfileInfo::Unavailable,
    }
}

/// What `/api/players/:id/statistics` says about a player.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerStatistics {
    /// The server does not share this player's statistics (or has none).
    Unavailable,
    /// Shared, but no hand has been recorded for the player yet.
    NoHands,
    /// Label/value pairs for the all-time, all-games row.
    Recorded(Vec<(String, String)>),
}

/// A player's all-time statistics. The server shares them for the signed-in
/// player and for players with a public profile (403 otherwise).
pub async fn fetch_statistics(player_id: &str) -> PlayerStatistics {
    let Ok(data) =
        api::get::<Value>(&format!("/api/players/{}/statistics", player_id), Auth::Bearer).await
    else {
        return PlayerStatistics::Unavailable;
    };
    let rows = data.get("statistics").and_then(Value::as_array);
    let text = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
    // One row per period and game type; the lobby shows the overall one.
    let Some(row) = rows.and_then(|rows| {
        rows.iter()
            .find(|row| {
                text(row, "period").as_deref() == Some("all_time")
                    && text(row, "gameType").as_deref() == Some("all")
            })
            .or_else(|| rows.first())
    }) else {
        return PlayerStatistics::Unavailable;
    };
    let number = |key: &str| row.get(key).and_then(Value::as_f64);
    let hands_played = number("handsPlayed").unwrap_or(0.0);
    if hands_played < 1.0 {
        return PlayerStatistics::NoHands;
    }
    let mut stats = vec![("Hands played".to_string(), format_chips(hands_played as i64))];
    if let Some(won) = number("handsWon") {
        stats.push((
            "Hands won".to_string(),
            format!("{} ({:.0}%)", format_chips(won as i64), won / hands_played * 100.0),
        ));
    }
    if let Some(winnings) = number("winnings") {
        stats.push(("Net winnings".to_string(), format!("{} chips", signed_chips(winnings as i64))));
    }
    if let Some(roi) = number("roi") {
        stats.push(("Return on buy-ins".to_string(), format!("{:+.1}%", roi)));
    }
    if let Some(last_active) = number("lastActiveAt").filter(|ms| *ms > 0.0) {
        stats.push(("Last hand".to_string(), time_ago(last_active)));
    }
    PlayerStatistics::Recorded(stats)
}

// ---------------------------------------------------------------------------
// Browser-only favourites (fallback for a backend without a friends API)
// ---------------------------------------------------------------------------

/// A player saved to this browser's favourites list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Favourite {
    pub id: String,
    pub username: String,
    /// Milliseconds since the epoch.
    pub added_at: f64,
}

pub fn favourites() -> Vec<Favourite> {
    LocalStorage::get::<Vec<Favourite>>(FAVOURITES_KEY).unwrap_or_default()
}

pub fn add_favourite(id: &str, username: &str) -> Vec<Favourite> {
    let mut list = favourites();
    if !list.iter().any(|favourite| favourite.id == id) {
        list.push(Favourite {
            id: id.to_string(),
            username: username.to_string(),
            added_at: js_sys::Date::now(),
        });
        list.sort_by_key(|favourite| favourite.username.to_lowercase());
        let _ = LocalStorage::set(FAVOURITES_KEY, &list);
    }
    list
}

pub fn remove_favourite(id: &str) -> Vec<Favourite> {
    let mut list = favourites();
    list.retain(|favourite| favourite.id != id);
    let _ = LocalStorage::set(FAVOURITES_KEY, &list);
    list
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

/// `12500` -> `12,500`.
pub fn format_chips(amount: i64) -> String {
    let digits = amount.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if amount < 0 {
        out.insert(0, '-');
    }
    out
}

pub fn format_stakes(small_blind: i64, big_blind: i64) -> String {
    format!("{}/{}", format_chips(small_blind), format_chips(big_blind))
}

pub fn game_type_name(game_type: &GameType) -> &'static str {
    match game_type {
        GameType::TexasHoldem => "Texas Hold'em",
        GameType::Omaha => "Omaha",
        GameType::OmahaHiLo => "Omaha Hi-Lo",
        GameType::SevenCardStud => "Seven Card Stud",
    }
}

/// "just now", "5 min ago", "3 h ago", "2 d ago".
pub fn time_ago(timestamp_ms: f64) -> String {
    let seconds = ((js_sys::Date::now() - timestamp_ms) / 1000.0).max(0.0);
    if seconds < 60.0 {
        "just now".to_string()
    } else if seconds < 3600.0 {
        format!("{} min ago", (seconds / 60.0) as i64)
    } else if seconds < 86_400.0 {
        format!("{} h ago", (seconds / 3600.0) as i64)
    } else {
        format!("{} d ago", (seconds / 86_400.0) as i64)
    }
}

/// Current local time as `HH:MM:SS`.
pub fn clock_time() -> String {
    let now = js_sys::Date::new_0();
    format!(
        "{:02}:{:02}:{:02}",
        now.get_hours(),
        now.get_minutes(),
        now.get_seconds()
    )
}

/// First letter of a name, upper-cased, for avatar circles.
pub fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

// ---------------------------------------------------------------------------
// Browser helpers
// ---------------------------------------------------------------------------

/// Copy text with `navigator.clipboard.writeText`. Returns false when the
/// browser has no clipboard API (the caller then shows the text instead).
pub fn copy_to_clipboard(text: &str) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let get = |target: &JsValue, key: &str| js_sys::Reflect::get(target, &JsValue::from_str(key)).ok();
    let Some(clipboard) = get(&window, "navigator").and_then(|nav| get(&nav, "clipboard")) else {
        return false;
    };
    if clipboard.is_undefined() || clipboard.is_null() {
        return false;
    }
    let Some(write) = get(&clipboard, "writeText").and_then(|f| f.dyn_into::<js_sys::Function>().ok())
    else {
        return false;
    };
    write.call1(&clipboard, &JsValue::from_str(text)).is_ok()
}

// ---------------------------------------------------------------------------
// Table invites and seat watches (`/api/notifications/invite`, `/watch`)
// ---------------------------------------------------------------------------

/// Presence changes re-dispatched by the app's notification socket:
/// a window `CustomEvent` with detail `{playerId, online}`.
pub const PRESENCE_EVENT: &str = "primo-presence";
/// Dispatched each time the notification socket (re)connects; presence may
/// have changed unseen, so friends are read again.
pub const NOTIFY_RECONNECT_EVENT: &str = "primo-notify-reconnect";

/// A seat watch lasts this long on the server.
pub const WATCH_HOURS: u32 = 24;
/// Most tables one player can watch at once.
pub const WATCH_MAX_TABLES: usize = 20;

/// "in 42 seconds" / "in 4 minutes" for a server `retryAfter`.
fn wait_text(seconds: u64) -> String {
    if seconds < 90 {
        format!("in {} second{}", seconds.max(1), if seconds == 1 { "" } else { "s" })
    } else {
        format!("in about {} minutes", (seconds + 59) / 60)
    }
}

/// The text for a refused invitation, from `error.code`:
/// `SELF_INVITE`, `DUPLICATE_INVITE` and `INVITE_COOLDOWN` (both with
/// `retryAfter` seconds), `INVITE_UNAVAILABLE` (not friends, blocked or
/// table alerts off: the server keeps which one private),
/// `TABLE_UNAVAILABLE` (not a public cash table, e.g. a club table) and
/// `NOTIFICATION_RATE_LIMIT`.
fn invite_refusal(code: Option<&str>, retry_after: Option<u64>, message: &str) -> String {
    let again = |fallback: &str| retry_after.map(wait_text).unwrap_or_else(|| fallback.to_string());
    match code {
        Some("SELF_INVITE") => "You cannot invite yourself.".to_string(),
        Some("DUPLICATE_INVITE") => format!(
            "You already invited this friend to this table. You can invite them here again {}.",
            again("in a few minutes")
        ),
        Some("INVITE_COOLDOWN") => format!(
            "You invited this friend a moment ago. You can send them another invitation {}.",
            again("in a minute")
        ),
        Some("INVITE_UNAVAILABLE") => "The invitation could not be delivered. You may no longer be friends, or they are not taking table invitations.".to_string(),
        Some("TABLE_UNAVAILABLE") => "Only tables in the public list can be shared by invitation. For a private table, copy its invite link instead.".to_string(),
        Some("NOTIFICATION_RATE_LIMIT") => format!(
            "Too many invitations and seat watches in a minute. Try again {}.",
            again("in a minute")
        ),
        // A server that sends no code (before release 5B.1).
        None if message == "Invitation unavailable or already sent" => "The invitation was not sent. You can invite the same friend once a minute (and to the same table once every five minutes); it also fails if you are no longer friends or they have turned table alerts off.".to_string(),
        None if message == "Table unavailable or watch limit reached" => "Only tables in the public list can be shared by invitation. For a private table, copy its invite link instead.".to_string(),
        _ => message.to_string(),
    }
}

/// The text for a refused seat watch: `TABLE_UNAVAILABLE`, `WATCH_LIMIT`
/// (already watching 20 other tables) or `NOTIFICATION_RATE_LIMIT`.
fn watch_refusal(code: Option<&str>, retry_after: Option<u64>, message: &str) -> String {
    match code {
        Some("TABLE_UNAVAILABLE") => "This table is no longer in the public list, so it cannot be watched.".to_string(),
        Some("WATCH_LIMIT") => format!(
            "You are already watching {} tables, which is the most allowed. Cancel one of your watches first.",
            WATCH_MAX_TABLES
        ),
        Some("NOTIFICATION_RATE_LIMIT") => format!(
            "Too many invitations and seat watches in a minute. Try again {}.",
            retry_after.map(wait_text).unwrap_or_else(|| "in a minute".to_string())
        ),
        // A server that sends no code (before release 5B.1): one message for two causes.
        None if message == "Table unavailable or watch limit reached" => format!(
            "The watch was not set: either this table has left the public list, or you are already watching {} tables.",
            WATCH_MAX_TABLES
        ),
        _ => message.to_string(),
    }
}

/// Invite an accepted friend to a listed public cash table
/// (`POST /api/notifications/invite {tableId, playerId}`). The friend gets a
/// notification linking to the table; no seat, chips or password are held or
/// sent. `Err` carries text for the player (see `invite_refusal`).
pub async fn invite_friend(table_id: &str, player_id: &str) -> Result<(), String> {
    let result: Result<Value, PokerError> = api::post(
        "/api/notifications/invite",
        &json!({ "tableId": table_id, "playerId": player_id }),
        Auth::Bearer,
    )
    .await;
    match result {
        Ok(_) => Ok(()),
        Err(error) => {
            let (code, retry_after) = (api::error_code(&error), api::retry_after_seconds(&error));
            let message = error_text(error);
            note_rate_limit(&message);
            Err(invite_refusal(code.as_deref(), retry_after, &message))
        }
    }
}

/// What the server said about a seat watch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WatchAnswer {
    /// The table is full and the player will be told when a seat opens.
    Watching,
    /// The watch is off (cancelled).
    NotWatching,
    /// A seat is free right now, so there is nothing to wait for.
    SeatFree,
}

/// Start or cancel "tell me when a seat opens" for a full public table
/// (`POST /api/notifications/watch {tableId, enabled}`).
pub async fn watch_table(table_id: &str, enabled: bool) -> Result<WatchAnswer, String> {
    let result: Result<Value, PokerError> = api::post(
        "/api/notifications/watch",
        &json!({ "tableId": table_id, "enabled": enabled }),
        Auth::Bearer,
    )
    .await;
    match result {
        Ok(answer) => {
            let flag = |key: &str| answer.get(key).and_then(Value::as_bool).unwrap_or(false);
            Ok(if flag("available") {
                WatchAnswer::SeatFree
            } else if flag("watching") {
                WatchAnswer::Watching
            } else {
                WatchAnswer::NotWatching
            })
        }
        Err(error) => {
            let (code, retry_after) = (api::error_code(&error), api::retry_after_seconds(&error));
            let message = error_text(error);
            note_rate_limit(&message);
            Err(watch_refusal(code.as_deref(), retry_after, &message))
        }
    }
}

/// Read `data.watches` of `GET /api/notifications/watch`:
/// table id -> when the watch runs out (Unix ms). Entries that have already
/// run out, or lack an id, are left out.
fn watches_from(data: &Value, now: f64) -> std::collections::HashMap<String, f64> {
    data.get("watches")
        .and_then(Value::as_array)
        .map(|watches| {
            watches
                .iter()
                .filter_map(|watch| {
                    let table_id = watch.get("tableId")?.as_str()?.to_string();
                    // A watch without an expiry is still a watch.
                    let until = watch.get("expiresAt").and_then(Value::as_f64).unwrap_or(f64::INFINITY);
                    (until > now && !table_id.is_empty()).then_some((table_id, until))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The player's active seat watches, from the server
/// (`GET /api/notifications/watch`): the same on every device, and gone once
/// a watch is fulfilled, cancelled or expired.
pub async fn fetch_watches() -> Result<std::collections::HashMap<String, f64>, String> {
    let data: Value = api::get("/api/notifications/watch", Auth::Bearer).await.map_err(error_text)?;
    Ok(watches_from(&data, js_sys::Date::now()))
}

/// Earlier versions kept the watches in this browser because the server
/// could not list them; that copy is no longer read and is removed.
pub fn drop_browser_watches(my_id: &str) {
    LocalStorage::delete(format!("primo_poker_seat_watches:{}", my_id));
}

// ---------------------------------------------------------------------------
// Links to the support pages (`/support/new?kind=&player=&name=`)
// ---------------------------------------------------------------------------

/// Query of the new-case form; the form prefills itself from it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SupportQuery {
    /// `support`, `report` or `appeal`.
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl SupportQuery {
    /// Report another player.
    pub fn report(player_id: &str, username: &str) -> Self {
        Self {
            kind: "report",
            player: Some(player_id.to_string()),
            name: Some(username.to_string()),
        }
    }

    /// Ask staff for help.
    pub fn help() -> Self {
        Self { kind: "support", player: None, name: None }
    }
}

// ---------------------------------------------------------------------------
// Rate limits (`429` + `Retry-After`)
// ---------------------------------------------------------------------------

thread_local! {
    /// Until when (ms since the epoch) the server asked this player to hold off.
    static RATE_LIMITED_UNTIL: Cell<f64> = const { Cell::new(0.0) };
}

/// Wait used when a 429 carried no `Retry-After`.
const DEFAULT_RATE_LIMIT_WAIT_MS: f64 = 30_000.0;

/// How long the shared client's rate-limit message asks to wait, in
/// milliseconds; `None` when the message is not a rate-limit one. The client
/// words a 429 as "Too many requests. Try again in N seconds." (or "in about
/// N minutes", or "Wait a moment" without a `Retry-After`).
pub fn rate_limit_wait_ms(message: &str) -> Option<f64> {
    if !message.starts_with("Too many requests") {
        return None;
    }
    let number = message
        .split(|character: char| !character.is_ascii_digit())
        .find(|part| !part.is_empty())
        .and_then(|digits| digits.parse::<f64>().ok());
    Some(match number {
        Some(minutes) if message.contains("minute") => minutes * 60_000.0,
        Some(seconds) => seconds.max(1.0) * 1_000.0,
        None => DEFAULT_RATE_LIMIT_WAIT_MS,
    })
}

/// Call with every error a list or poll gets back. A rate-limit answer pauses
/// all background refreshes on the lobby and tournament pages until the
/// server's `Retry-After` has passed; returns true in that case.
pub fn note_rate_limit(message: &str) -> bool {
    match rate_limit_wait_ms(message) {
        Some(wait) => {
            let until = js_sys::Date::now() + wait;
            RATE_LIMITED_UNTIL.with(|cell| cell.set(cell.get().max(until)));
            true
        }
        None => false,
    }
}

/// Whole seconds left of a rate-limit pause, if one is running.
pub fn rate_limit_seconds_left() -> Option<u32> {
    let left = RATE_LIMITED_UNTIL.with(Cell::get) - js_sys::Date::now();
    (left > 0.0).then(|| (left / 1_000.0).ceil() as u32)
}

/// Background refreshes must not run: the tab is hidden or the server asked
/// for a pause.
pub fn polls_paused() -> bool {
    page_hidden() || rate_limit_seconds_left().is_some()
}

/// "Updates resume in 12 seconds." while a rate-limit pause is running.
pub fn rate_limit_pause_text() -> Option<String> {
    rate_limit_seconds_left().map(|seconds| match seconds {
        1 => "Updates are paused and resume in 1 second.".to_string(),
        seconds if seconds < 120 => format!("Updates are paused and resume in {} seconds.", seconds),
        seconds => format!("Updates are paused and resume in about {} minutes.", seconds.div_ceil(60)),
    })
}

/// True while the browser tab is in the background.
pub fn page_hidden() -> bool {
    web_sys::window()
        .and_then(|window| window.document())
        .map(|document| document.hidden())
        .unwrap_or(false)
}

#[cfg(test)]
mod release_5a1_tests {
    use super::*;

    #[test]
    fn coded_refusals_have_one_sentence_everywhere() {
        // Phase 7A.1 V2, V3, V5 and the held seat of 7C.
        assert!(coded_text("SEAT_HELD").unwrap().contains("held for a player on the waitlist"));
        assert!(coded_text("SEAT_HELD").unwrap().contains("no chips were taken"));
        assert_eq!(coded_text("TOURNAMENT_FORBIDDEN"), Some(crate::services::tournament_service::ORGANISER_ONLY));
        assert!(coded_text("INVALID_CLUB_INPUT").unwrap().contains("club was not recognised"));
        assert!(coded_text("PAYLOAD_TOO_LARGE").unwrap().contains("Shorten it"));
        // The launch codes of 7A use the site-wide sentences.
        for code in ["PLAYER_CAPACITY", "FEATURE_DISABLED", "FINANCIAL_FREEZE", "MAINTENANCE"] {
            assert_eq!(coded_text(code), crate::services::status_service::explain(code), "{}", code);
            assert!(coded_text(code).is_some(), "{}", code);
        }
        // Codes with their own handling elsewhere are left alone.
        for code in ["CLUB_FORBIDDEN", "MATCH_CONFLICT", "INVALID_PAGINATION", "SOMETHING_NEW", ""] {
            assert_eq!(coded_text(code), None, "{}", code);
        }
    }


    #[test]
    fn close_refusals_are_explained() {
        assert!(close_refusal("Close an empty cash table only").contains("once everyone has left"));
        assert!(close_refusal("Club manager required").contains("manager or the owner"));
        assert!(close_refusal("Table not found").contains("already closed"));
        assert_eq!(close_refusal("Close failed"), "Close failed");
    }

    #[test]
    fn friend_refusals_are_read_from_the_code() {
        assert_eq!(friend_refusal(Some("FRIENDSHIP_CONFLICT"), "Players are already friends"), Ok(SocialOutcome::AlreadyLinked));
        assert_eq!(friend_refusal(Some("FRIEND_REQUEST_NOT_FOUND"), "Friend request not found"), Ok(SocialOutcome::AlreadyGone));
        assert!(friend_refusal(Some("PLAYER_BLOCKED"), "Cannot send friend request to this player").unwrap_err().contains("blocked"));
        assert!(friend_refusal(Some("INVALID_FRIEND"), "Cannot send friend request to yourself").unwrap_err().contains("yourself"));
    }

    #[test]
    fn uncoded_friend_refusals_fall_back_to_the_message() {
        assert_eq!(friend_refusal(None, "Friend request already exists"), Ok(SocialOutcome::AlreadyLinked));
        assert_eq!(friend_refusal(None, "Friend request not found"), Ok(SocialOutcome::AlreadyGone));
        // With a code, the message is never interpreted.
        assert_eq!(friend_refusal(Some("SOMETHING_NEW"), "Friend request already exists"), Err("Friend request already exists".to_string()));
        assert!(friend_refusal(Some("PLAYER_NOT_FOUND"), "Player not found").unwrap_err().contains("no longer exists"));
        assert!(friend_refusal(Some("INVALID_INPUT"), "Invalid receiverId").unwrap_err().contains("did not recognise"));
    }

    #[test]
    fn invite_refusals_have_their_own_text_and_wait() {
        assert!(invite_refusal(Some("SELF_INVITE"), None, "Cannot invite yourself").contains("yourself"));
        assert!(invite_refusal(Some("DUPLICATE_INVITE"), Some(219), "Invitation already sent").contains("again in about 4 minutes"));
        assert!(invite_refusal(Some("INVITE_COOLDOWN"), Some(42), "Wait before inviting again").contains("in 42 seconds"));
        assert!(invite_refusal(Some("INVITE_COOLDOWN"), None, "Wait before inviting again").contains("in a minute"));
        assert!(invite_refusal(Some("INVITE_UNAVAILABLE"), None, "Invitation unavailable").contains("could not be delivered"));
        assert!(invite_refusal(Some("TABLE_UNAVAILABLE"), None, "Table unavailable").contains("public list"));
        assert!(invite_refusal(Some("NOTIFICATION_RATE_LIMIT"), Some(1), "Too many").contains("in 1 second."));
        assert!(invite_refusal(None, None, "Invitation unavailable or already sent").contains("once a minute"));
        assert_eq!(invite_refusal(Some("INVALID_INPUT"), None, "Invalid notification request"), "Invalid notification request");
    }

    #[test]
    fn watch_refusals_tell_the_two_causes_apart() {
        assert!(watch_refusal(Some("TABLE_UNAVAILABLE"), None, "Table unavailable").contains("no longer in the public list"));
        assert!(watch_refusal(Some("WATCH_LIMIT"), None, "Seat watch limit reached").contains("already watching 20"));
        assert!(watch_refusal(None, None, "Table unavailable or watch limit reached").contains("either"));
    }

    #[test]
    fn featured_badges_are_read_in_order() {
        let profile = json!({"displayName": "x", "featuredBadgeIds": ["first-win", "", "first-hand", "first-win", 7]});
        assert_eq!(featured_badge_ids(&profile), ["first-win", "first-hand"]);
        assert!(featured_badge_ids(&json!({"displayName": "x"})).is_empty());
        assert!(featured_badge_ids(&json!({"featuredBadgeIds": null})).is_empty());
    }

    #[test]
    fn watches_come_from_the_server_list() {
        let data = json!({"watches": [{"tableId": "t1", "expiresAt": 2000.0}, {"tableId": "old", "expiresAt": 500.0}, {"expiresAt": 9000.0}, {"tableId": "t2"}]});
        let watches = watches_from(&data, 1000.0);
        assert_eq!(watches.len(), 2);
        assert_eq!(watches.get("t1"), Some(&2000.0));
        assert!(watches.contains_key("t2"));
        assert!(watches_from(&json!({}), 0.0).is_empty());
    }

    #[test]
    fn block_and_note_refusals_are_read_from_the_code() {
        assert!(block_refusal(Some("PLAYER_NOT_FOUND"), "Player not found").contains("no longer exists"));
        assert!(block_refusal(Some("INVALID_PLAYER"), "Invalid player").contains("yourself"));
        assert_eq!(block_refusal(None, "Block failed"), "Block failed");
        assert!(note_refusal(Some("INVALID_NOTE"), None, "Invalid note or subject").contains("cannot be empty"));
        assert!(note_refusal(Some("PLAYER_NOT_FOUND"), None, "Player not found").contains("no longer exists"));
    }

    #[test]
    fn deletion_outcome_follows_the_server() {
        assert_eq!(deletion_outcome(&json!({"message": "Friend removed", "outcome": "removed"}), SocialOutcome::Withdrawn), SocialOutcome::Removed);
        assert_eq!(deletion_outcome(&json!({"outcome": "withdrawn"}), SocialOutcome::Removed), SocialOutcome::Withdrawn);
        assert_eq!(deletion_outcome(&json!({"message": "Friend removed"}), SocialOutcome::Withdrawn), SocialOutcome::Withdrawn);
    }

    #[test]
    fn long_note_names_the_servers_limit() {
        assert_eq!(note_refusal(Some("NOTE_TOO_LONG"), Some(1200), "Note must be at most 1200 characters"), "The note is too long. Notes can be up to 1200 characters.");
        assert!(note_refusal(Some("NOTE_TOO_LONG"), None, "x").contains("1000"));
        assert_eq!(note_refusal(None, None, "Note failed"), "Note failed");
    }

    #[test]
    fn friends_list_uses_its_own_display_name() {
        let row = json!({"friendshipId": 1, "userId": "p1", "username": "pt_ab", "displayName": "pt Zebra"});
        assert_eq!(friend_from(&row).unwrap().display_name, "pt Zebra");
        let bare = json!({"friendshipId": 1, "userId": "p1", "username": "pt_ab"});
        assert_eq!(friend_from(&bare).unwrap().display_name, "pt_ab");
    }
}

#[cfg(test)]
mod paged_listing_tests {
    use super::*;

    fn query() -> ListingQuery {
        ListingQuery { filter: default_filter(), search: String::new(), sort: RoomSort::Recent }
    }

    fn row(id: &str, occupied: u8, seats: u8) -> LobbyTable {
        LobbyTable {
            room: GameRoom {
                id: id.to_string(),
                name: format!("pt {}", id),
                game_type: GameType::TexasHoldem,
                current_players: occupied,
                max_players: seats,
                small_blind: 1,
                big_blind: 2,
                min_buy_in: 40,
                max_buy_in: 200,
                is_private: false,
                is_active: false,
                created_at: chrono::Utc::now(),
            },
            players: Vec::new(),
            players_known: false,
            betting: Some("no_limit".to_string()),
            hand_in_progress: false,
            last_activity_ms: None,
            created_ms: None,
            remembered: false,
            listed: true,
            avg_pot: 0,
            hands_per_hour: 0,
            waiting: 0,
            available: Some((seats - occupied) as i64),
        }
    }

    fn ids(tables: &[LobbyTable]) -> Vec<&str> {
        tables.iter().map(|table| table.room.id.as_str()).collect()
    }

    #[test]
    fn the_default_view_asks_for_live_tables_one_page() {
        assert_eq!(query().key(), "occupiedOnly=true");
        assert_eq!(query().path(LISTING_PAGE_SIZE, 0), "/api/lobby/tables?limit=30&occupiedOnly=true");
        assert_eq!(query().path(30, 60), "/api/lobby/tables?limit=30&cursor=60&occupiedOnly=true");
        // Never more than the server gives in one read, never zero.
        assert!(query().path(500, 0).starts_with("/api/lobby/tables?limit=100&"));
        assert!(query().path(0, 0).starts_with("/api/lobby/tables?limit=1&"));
    }

    #[test]
    fn every_filter_is_sent_once_with_the_servers_names() {
        let mut query = query();
        query.filter.show_empty_rooms = true;
        assert_eq!(query.key(), "");
        assert_eq!(query.path(30, 0), "/api/lobby/tables?limit=30");
        query.filter.show_full_rooms = false;
        query.filter.min_stakes = Some(11);
        query.filter.max_stakes = Some(50);
        query.filter.game_types = vec![GameType::Omaha];
        query.filter.max_players_filter = Some(6);
        query.search = "  Pt Acc & more  ".to_string();
        query.sort = RoomSort::StakesLowHigh;
        let key = query.key();
        assert_eq!(key, "hasSeats=true&search=pt%20acc%20%26%20more&minStakes=11&maxStakes=50&game_type=omaha&sort=stakes_asc");
        // The table size has no server filter: it is not sent.
        assert!(!key.contains("axPlayers") && !key.contains("seats_available"));
        let mut names: Vec<&str> = key.split('&').map(|part| part.split('=').next().unwrap()).collect();
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count);
        // A reversed range would be refused: it is sent in order.
        query.filter.min_stakes = Some(50);
        query.filter.max_stakes = Some(11);
        assert!(query.key().contains("minStakes=11&maxStakes=50"));
        assert_eq!(RoomSort::MostPlayers.wire(), Some("players_desc"));
        assert_eq!(RoomSort::StakesHighLow.wire(), Some("stakes_desc"));
        assert_eq!(RoomSort::Recent.wire(), None);
        // A long search is cut to a table name's length.
        query.search = "x".repeat(200);
        assert_eq!(query.search_text().len(), SEARCH_MAX);
        // A game the server does not deal is not asked for.
        query.filter.game_types = vec![GameType::SevenCardStud];
        assert!(query.unanswerable() && !query.key().contains("game_type"));
    }

    #[test]
    fn a_listing_answer_gives_rows_and_the_filtered_total() {
        let answer = json!({
            "tables": [
                {"id": "a", "name": "pt a", "gameType": "texas_holdem", "bettingStructure": "no_limit", "isActive": true,
                 "minBuyIn": 100, "maxBuyIn": 400, "stakes": {"smallBlind": 1, "bigBlind": 2, "currency": "chips"},
                 "seats": {"total": 2, "occupied": 1, "available": 0}, "statistics": {"avgPot": 12, "handsPerHour": 30, "playersPerFlop": 0},
                 "waitingList": 3},
                {"id": "a", "name": "repeat", "stakes": {"smallBlind": 1, "bigBlind": 2}},
                {"id": "club", "name": "club game", "clubId": "c1", "stakes": {"smallBlind": 1, "bigBlind": 2}},
                {"id": "broken"}
            ],
            "pagination": {"total": 41, "hasMore": true, "cursor": "30"}
        });
        let page = parse_listing(&answer);
        assert_eq!(page.total, 41);
        assert_eq!(ids(&page.rows), vec!["a"]);
        let table = &page.rows[0];
        assert_eq!((table.room.current_players, table.room.max_players, table.available, table.waiting), (1, 2, Some(0), 3));
        assert!(table.seats_held() && table.listed && !table.players_known);
        assert!(is_club_table("club"));
        // A community game's table is members-only in the same way.
        assert!(members_only(&json!({"communityId": "g"})) && members_only(&json!({"clubId": "c"})));
        assert!(!members_only(&json!({"communityId": "", "clubId": null})) && !members_only(&json!({"id": "t"})));
        // An older server answers with a bare array: the rows are the total.
        let bare = json!([{"id": "b", "name": "pt b", "smallBlind": 1, "bigBlind": 2}]);
        assert_eq!(parse_listing(&bare).total, 1);
        assert_eq!(parse_listing(&json!({})), ListingPage::default());
    }

    #[test]
    fn a_block_replaces_its_rows_and_a_table_appears_once() {
        let held: Vec<LobbyTable> = ["a", "b", "c", "d", "e"].iter().map(|id| row(id, 1, 6)).collect();
        // The first block again, with one table gone and one new.
        let block = vec![row("n", 2, 6), row("a", 3, 6), row("c", 1, 6)];
        let merged = merge_rows(&held, block, 0, 3, 5);
        assert_eq!(ids(&merged), vec!["n", "a", "c", "d", "e"]);
        assert_eq!(merged[1].room.current_players, 3);
        // "Show more": the next block is appended; a row that shifted into it is not doubled.
        let merged = merge_rows(&held, vec![row("e", 1, 6), row("f", 1, 6)], 5, 3, 6);
        assert_eq!(ids(&merged), vec!["a", "b", "c", "d", "e", "f"]);
        // A short block is the end of the list; nothing stays beyond the total.
        let merged = merge_rows(&held, vec![row("a", 1, 6)], 0, 3, 1);
        assert_eq!(ids(&merged), vec!["a"]);
        let merged = merge_rows(&held, Vec::new(), 0, 30, 0);
        assert!(merged.is_empty());
        // New filters: nothing is held.
        assert_eq!(ids(&merge_rows(&[], vec![row("z", 1, 2)], 0, 30, 1)), vec!["z"]);
    }

    #[test]
    fn remembered_tables_come_first_and_are_not_doubled() {
        let mut private = row("p", 0, 6);
        private.listed = true; // carried from an earlier answer
        private.remembered = true;
        let mut seen = row("a", 1, 6);
        seen.remembered = true;
        seen.players_known = true;
        seen.players = vec![SeatedPlayer { id: "me".to_string(), username: "pt_me".to_string(), chips: 100, seat: 0 }];
        let mut listing_a = row("a", 1, 6);
        listing_a.waiting = 2;
        let tables = combine(&[private, seen], &[listing_a, row("b", 2, 6)]);
        assert_eq!(ids(&tables), vec!["p", "a", "b"]);
        assert!(!tables[0].listed && tables[0].remembered);
        assert!(tables[1].listed && tables[1].remembered && tables[1].players_known && tables[1].waiting == 2);
        assert!(tables[2].listed && !tables[2].remembered);

        // Groups: seated tables apart, visited ones by the same filters, the rest in the server's order.
        let now = 1_000_000_000.0;
        let (visited, others) = visible_tables(&tables, &query(), "me", now);
        assert!(visited.is_empty(), "an idle empty table is not part of the live view");
        assert_eq!(ids(&others), vec!["b"]);
        let mut include = query();
        include.filter.show_empty_rooms = true;
        assert_eq!(ids(&visible_tables(&tables, &include, "me", now).0), vec!["p"]);
        assert_eq!(ids(&visible_tables(&tables, &include, "someone", now).0), vec!["p", "a"]);
    }

    #[test]
    fn an_unlisted_table_is_filtered_like_the_server_would() {
        let now = 1_000_000_000.0;
        let mut table = row("p", 0, 6);
        table.listed = false;
        // Live view: an empty table shows for ten minutes after its last activity.
        table.last_activity_ms = Some(now - 9.0 * 60_000.0);
        assert!(matches_filter(&table, &query(), now));
        table.last_activity_ms = Some(now - 11.0 * 60_000.0);
        assert!(!matches_filter(&table, &query(), now));
        table.last_activity_ms = None;
        table.created_ms = Some(now - 1_000.0);
        assert!(matches_filter(&table, &query(), now));
        table.created_ms = None;
        assert!(!matches_filter(&table, &query(), now));
        table.room.current_players = 1;
        assert!(matches_filter(&table, &query(), now));

        let mut query = query();
        query.search = "PT P".to_string();
        assert!(matches_filter(&table, &query, now));
        query.search = "other".to_string();
        assert!(!matches_filter(&table, &query, now));
        query.search.clear();
        query.filter.min_stakes = Some(11);
        assert!(!matches_filter(&table, &query, now));
        query.filter.min_stakes = None;
        query.filter.max_players_filter = Some(2);
        assert!(!matches_filter(&table, &query, now) && !size_matches(&table, &query.filter));
        query.filter.max_players_filter = Some(6);
        assert!(matches_filter(&table, &query, now));
        // "Hide full tables" also hides a table whose free seats are all held.
        query.filter.show_full_rooms = false;
        table.available = Some(0);
        assert!(!matches_filter(&table, &query, now));
        table.available = Some(2);
        assert!(matches_filter(&table, &query, now));
        query.filter.game_types = vec![GameType::Omaha];
        assert!(!matches_filter(&table, &query, now));
    }
}
