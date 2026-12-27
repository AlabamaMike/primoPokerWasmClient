// Table (room) operations against the serverless backend.
//
// The deployed backend has no table registry: `GET /api/tables` only reports
// a table when asked for it by id. Until the lobby API (`/api/lobby/tables`)
// is deployed, the client keeps the ids of tables it has created or joined in
// localStorage and looks each one up. Tables made elsewhere are reached with
// "join by table ID".
use chrono::Utc;
use gloo_storage::{LocalStorage, Storage};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::services::protocol::{
    game_type_from_wire, game_type_to_wire, TableConfig, TableSnapshot,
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

fn room_from_snapshot(table_id: &str, snapshot: &TableSnapshot) -> Option<GameRoom> {
    let config = snapshot.config.as_ref()?;
    Some(GameRoom {
        id: table_id.to_string(),
        name: config.name.clone(),
        game_type: game_type_from_wire(&config.game_type),
        current_players: snapshot.players.len() as u8,
        max_players: config.max_players,
        small_blind: config.small_blind,
        big_blind: config.big_blind,
        min_buy_in: config.min_buy_in,
        max_buy_in: config.max_buy_in,
        is_private: config.is_private,
        is_active: snapshot.is_active,
        created_at: Utc::now(),
    })
}

/// Lobby listing entry, as returned by `/api/lobby/tables` on newer backends.
fn room_from_listing(entry: &Value) -> Option<GameRoom> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let number = |value: Option<&Value>| value.and_then(Value::as_f64).map(|n| n as i64);
    let stakes = entry.get("stakes");
    let small_blind = number(stakes.and_then(|s| s.get("smallBlind")))
        .or_else(|| number(entry.get("smallBlind")))?;
    let big_blind = number(stakes.and_then(|s| s.get("bigBlind")))
        .or_else(|| number(entry.get("bigBlind")))?;
    Some(GameRoom {
        id: text("id").or_else(|| text("tableId"))?.to_string(),
        name: text("name")?.to_string(),
        game_type: game_type_from_wire(text("gameType").unwrap_or("texas_holdem")),
        current_players: number(entry.get("playerCount").or_else(|| entry.get("currentPlayers")))
            .unwrap_or(0) as u8,
        max_players: number(entry.get("maxPlayers")).unwrap_or(9) as u8,
        small_blind,
        big_blind,
        min_buy_in: number(entry.get("minBuyIn")).unwrap_or(big_blind * 20),
        max_buy_in: number(entry.get("maxBuyIn")).unwrap_or(big_blind * 100),
        is_private: entry.get("isPrivate").and_then(Value::as_bool).unwrap_or(false),
        is_active: entry.get("isActive").and_then(Value::as_bool).unwrap_or(true),
        created_at: Utc::now(),
    })
}

/// Current state of one table, or `None` when no such table exists.
pub async fn get_table(table_id: &str) -> Result<Option<TableSnapshot>, PokerError> {
    let snapshot: TableSnapshot =
        api::get(&format!("/api/tables/{}", table_id), Auth::None).await?;
    Ok(snapshot.config.is_some().then_some(snapshot))
}

/// Rooms to show in the lobby.
pub async fn list_rooms() -> Result<Vec<GameRoom>, PokerError> {
    let mut rooms: Vec<GameRoom> = Vec::new();

    // Newer backends expose a real lobby listing.
    if let Ok(listing) = api::get::<Value>("/api/lobby/tables", Auth::None).await {
        let entries = listing
            .as_array()
            .or_else(|| listing.get("tables").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        rooms.extend(entries.iter().filter_map(room_from_listing));
    }

    // Tables this browser already knows about.
    let mut answered = false;
    let mut last_error = None;
    for table_id in known_table_ids() {
        if rooms.iter().any(|room| room.id == table_id) {
            continue;
        }
        match get_table(&table_id).await {
            Ok(Some(snapshot)) => {
                answered = true;
                rooms.extend(room_from_snapshot(&table_id, &snapshot));
            }
            Ok(None) => {
                answered = true;
                forget_table(&table_id);
            }
            Err(error) => last_error = Some(error),
        }
    }

    match last_error {
        Some(error) if rooms.is_empty() && !answered => Err(error),
        _ => Ok(rooms),
    }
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
pub async fn join_table(table_id: &str, buy_in: i64) -> Result<(), PokerError> {
    let result: Result<Value, PokerError> = api::post(
        &format!("/api/tables/{}/join", table_id),
        &json!({ "buyIn": buy_in }),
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
