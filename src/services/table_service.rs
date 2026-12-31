// Table (room) operations against the serverless backend.
//
// The deployed backend has no table registry: `GET /api/tables` only reports
// a table when asked for it by id. The client therefore keeps the ids of
// tables it has created or joined in localStorage (the lobby looks each one
// up and also asks for a server-side listing in case one is deployed).
use chrono::Utc;
use gloo_storage::{LocalStorage, Storage};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::services::protocol::{
    game_type_to_wire, TableConfig, TableSnapshot,
};
use crate::types::{GameRoom, PokerError, RoomConfig};

const KNOWN_TABLES_KEY: &str = "primo_poker_known_tables";
const MAX_KNOWN_TABLES: usize = 25;

pub fn known_table_ids() -> Vec<String> {
    LocalStorage::get::<Vec<String>>(KNOWN_TABLES_KEY).unwrap_or_default()
}

pub fn remember_table(table_id: &str) {
    let mut ids = known_table_ids();
    ids.retain(|id| id != table_id);
    ids.insert(0, table_id.to_string());
    ids.truncate(MAX_KNOWN_TABLES);
    let _ = LocalStorage::set(KNOWN_TABLES_KEY, &ids);
}

pub fn forget_table(table_id: &str) {
    let mut ids = known_table_ids();
    ids.retain(|id| id != table_id);
    let _ = LocalStorage::set(KNOWN_TABLES_KEY, &ids);
}

/// How to read a table or a tournament: with the bearer token whenever
/// there is one. A private club's games are described to the club's active
/// members only (anyone else, signed in or not, gets 404 "Table not
/// found"); public games answer either way.
pub fn read_auth() -> Auth {
    if api::access_token().is_some() {
        Auth::Bearer
    } else {
        Auth::None
    }
}

/// A club game's club, as the table page needs it: its name and whether
/// we may host (owner or manager: they can close an empty cash table).
/// From the club's lobby (`club_service::club_lobby`), which only active
/// members can read.
///
/// `Err(true)`: the club answers "not found", which is what it tells
/// anyone who is not (or no longer) an active member. `Err(false)`: the
/// read failed for another reason and says nothing about membership.
pub async fn club_of_game(club_id: &str) -> Result<(String, bool), bool> {
    match crate::services::club_service::club_lobby(club_id).await {
        Ok(club) => Ok((club.name, club.role.can_host())),
        Err(error) => Err(crate::services::club_service::is_unavailable(&error)),
    }
}

/// Current state of one table, or `None` when no such table exists.
///
/// The backend answers a lookup of an unknown id with 200 and a placeholder
/// table ("Poker Table") whose `config.id` is a fresh, different id, so a
/// snapshot only counts when its config carries the id that was asked for.
pub async fn get_table(table_id: &str) -> Result<Option<TableSnapshot>, PokerError> {
    let snapshot: TableSnapshot =
        api::get(&format!("/api/tables/{}", table_id), read_auth()).await?;
    let exists = snapshot
        .config
        .as_ref()
        .is_some_and(|config| config.id.is_empty() || config.id == table_id);
    Ok(exists.then_some(snapshot))
}

/// Create a table and return it as a lobby room.
pub async fn create_room(config: &RoomConfig) -> Result<GameRoom, PokerError> {
    let body = TableConfig {
        id: String::new(),
        name: config.name.trim().to_string(),
        game_type: game_type_to_wire(&config.game_type).to_string(),
        betting_structure: "no_limit".to_string(),
        game_format: "cash".to_string(),
        max_players: config.max_players,
        min_buy_in: config.min_buy_in,
        max_buy_in: config.max_buy_in,
        small_blind: config.small_blind,
        big_blind: config.big_blind,
        ante: 0,
        time_bank: 30,
        is_private: config.is_private,
        requires_password: None,
        password: config.password.clone().filter(|p| !p.is_empty()),
    };
    let created: Value = api::post("/api/tables", &body, Auth::Bearer).await?;
    let table_id = created
        .get("tableId")
        .and_then(Value::as_str)
        .ok_or_else(|| PokerError::GameError("The server did not return a table id".to_string()))?
        .to_string();
    remember_table(&table_id);

    Ok(GameRoom {
        id: table_id,
        name: body.name,
        game_type: config.game_type.clone(),
        current_players: 0,
        max_players: config.max_players,
        small_blind: config.small_blind,
        big_blind: config.big_blind,
        min_buy_in: config.min_buy_in,
        max_buy_in: config.max_buy_in,
        is_private: config.is_private,
        is_active: false,
        created_at: Utc::now(),
    })
}

/// Take a seat. Being seated already counts as success.
pub async fn join_table(table_id: &str, buy_in: i64, password: Option<&str>) -> Result<(), PokerError> {
    let body = match password.filter(|p| !p.is_empty()) {
        Some(password) => json!({ "buyIn": buy_in, "password": password }),
        None => json!({ "buyIn": buy_in }),
    };
    let result: Result<Value, PokerError> = api::post(
        &format!("/api/tables/{}/join", table_id),
        &body,
        Auth::Bearer,
    )
    .await;
    match result {
        Ok(_) => {}
        Err(PokerError::GameError(message)) if message.contains("already at table") => {}
        Err(error) => return Err(error),
    }
    remember_table(table_id);
    Ok(())
}

pub async fn leave_table(table_id: &str) -> Result<(), PokerError> {
    let _: Value = api::post(
        &format!("/api/tables/{}/leave", table_id),
        &json!({}),
        Auth::Bearer,
    )
    .await?;
    Ok(())
}

/// True when the backend answers. The table list is used rather than
/// `/api/health`, which reports 503 whenever any internal check is degraded.
pub async fn server_reachable() -> bool {
    api::get::<Value>("/api/tables", Auth::None).await.is_ok()
}
