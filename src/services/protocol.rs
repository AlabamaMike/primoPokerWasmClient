// Wire format of the serverless backend's table protocol.
//
// REST payloads and WebSocket messages are camelCase JSON. Every WebSocket
// frame, in both directions, is `{ "type": string, "payload": object,
// "timestamp": number }`.
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::types::GameType;

/// Accept any JSON number (the backend mixes ints and floats) as an i64.
fn lenient_i64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(Option::<f64>::deserialize(deserializer)?.unwrap_or(0.0) as i64)
}

pub fn game_type_to_wire(game_type: &GameType) -> &'static str {
    match game_type {
        GameType::TexasHoldem => "texas_holdem",
        GameType::Omaha => "omaha",
        GameType::OmahaHiLo => "omaha_hi_lo",
        GameType::SevenCardStud => "7_card_stud",
    }
}

pub fn game_type_from_wire(value: &str) -> GameType {
    match value {
        "omaha" => GameType::Omaha,
        "omaha_hi_lo" => GameType::OmahaHiLo,
        "7_card_stud" | "7_card_stud_hi_lo" => GameType::SevenCardStud,
        _ => GameType::TexasHoldem,
    }
}

/// Table configuration (`TableConfigSchema` on the backend).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub game_type: String,
    #[serde(default = "default_betting_structure")]
    pub betting_structure: String,
    #[serde(default = "default_game_format")]
    pub game_format: String,
    pub max_players: u8,
    #[serde(deserialize_with = "lenient_i64")]
    pub min_buy_in: i64,
    #[serde(deserialize_with = "lenient_i64")]
    pub max_buy_in: i64,
    #[serde(deserialize_with = "lenient_i64")]
    pub small_blind: i64,
    #[serde(deserialize_with = "lenient_i64")]
    pub big_blind: i64,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub ante: i64,
    #[serde(default = "default_time_bank", deserialize_with = "lenient_i64")]
    pub time_bank: i64,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

fn default_betting_structure() -> String {
    "no_limit".to_string()
}
fn default_game_format() -> String {
    "cash".to_string()
}
fn default_time_bank() -> i64 {
    30
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CardDto {
    pub suit: String,
    pub rank: String,
}

impl CardDto {
    pub fn suit_symbol(&self) -> &'static str {
        match self.suit.as_str() {
            "hearts" => "♥",
            "diamonds" => "♦",
            "clubs" => "♣",
            "spades" => "♠",
            _ => "?",
        }
    }

    pub fn is_red(&self) -> bool {
        matches!(self.suit.as_str(), "hearts" | "diamonds")
    }
}

/// A seated player as broadcast in `table_state_update`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerDto {
    pub id: String,
    pub username: String,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub chips: i64,
    #[serde(default)]
    pub status: String,
    /// Seat index (0-based).
    #[serde(default, deserialize_with = "lenient_i64")]
    pub position: i64,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub current_bet: i64,
    #[serde(default)]
    pub is_folded: bool,
    #[serde(default)]
    pub is_all_in: bool,
    #[serde(default)]
    pub is_button: bool,
    #[serde(default)]
    pub hole_cards: Option<Vec<CardDto>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameStateDto {
    pub phase: String,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub pot: i64,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub current_bet: i64,
    /// Id of the player whose turn it is.
    #[serde(default)]
    pub current_player: Option<String>,
    #[serde(default)]
    pub community_cards: Vec<CardDto>,
    #[serde(default)]
    pub dealer_id: Option<String>,
    #[serde(default)]
    pub small_blind_id: Option<String>,
    #[serde(default)]
    pub big_blind_id: Option<String>,
}

impl GameStateDto {
    pub fn phase_label(&self) -> &'static str {
        match self.phase.as_str() {
            "waiting" => "Waiting",
            "pre_flop" => "Pre-flop",
            "flop" => "Flop",
            "turn" => "Turn",
            "river" => "River",
            "showdown" => "Showdown",
            "finished" => "Hand complete",
            _ => "In play",
        }
    }

    pub fn is_betting_round(&self) -> bool {
        matches!(self.phase.as_str(), "pre_flop" | "flop" | "turn" | "river")
    }
}

/// `GET /api/tables/:id` response.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableSnapshot {
    #[serde(default)]
    pub table_id: Option<String>,
    /// Absent when no table has been created under this id.
    #[serde(default)]
    pub config: Option<TableConfig>,
    #[serde(default)]
    pub players: Vec<PlayerDto>,
    #[serde(default)]
    pub is_active: bool,
}

/// Messages pushed by the table over the WebSocket.
#[derive(Debug, Clone, PartialEq)]
pub enum TableEvent {
    /// The socket is open and the table accepted us.
    Connected,
    TableState {
        players: Vec<PlayerDto>,
        game: Option<GameStateDto>,
    },
    GameStarted,
    HoleCards(Vec<CardDto>),
    PlayerActed {
        player_id: String,
        username: String,
        action: String,
        amount: Option<i64>,
    },
    Chat {
        username: String,
        message: String,
    },
    /// We left our seat; the payload carries what is needed to sit back down.
    StoodUp {
        chip_count: i64,
        seat_index: Option<i64>,
    },
    Seated,
    GameEnded(String),
    Error(String),
    /// The socket closed (code, reason).
    Closed(u16, String),
    Other(String),
}

impl TableEvent {
    pub fn parse(text: &str) -> Option<TableEvent> {
        let frame: Value = serde_json::from_str(text).ok()?;
        let kind = frame.get("type")?.as_str()?.to_string();
        let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
        let text_field = |key: &str| {
            payload
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let number_field = |key: &str| payload.get(key).and_then(Value::as_f64).map(|n| n as i64);

        Some(match kind.as_str() {
            "connection_established" => TableEvent::Connected,
            "table_state_update" => TableEvent::TableState {
                players: serde_json::from_value(
                    payload.get("players").cloned().unwrap_or(Value::Null),
                )
                .unwrap_or_default(),
                game: payload
                    .get("gameState")
                    .cloned()
                    .and_then(|game| serde_json::from_value(game).ok()),
            },
            "game_started" => TableEvent::GameStarted,
            "hole_cards" => TableEvent::HoleCards(
                serde_json::from_value(payload.get("cards").cloned().unwrap_or(Value::Null))
                    .unwrap_or_default(),
            ),
            "player_action" => TableEvent::PlayerActed {
                player_id: text_field("playerId"),
                username: text_field("username"),
                action: text_field("action"),
                amount: number_field("amount"),
            },
            "chat_message" => TableEvent::Chat {
                username: text_field("username"),
                message: text_field("message"),
            },
            "stand_up_success" => TableEvent::StoodUp {
                chip_count: number_field("chipCount").unwrap_or(0),
                seat_index: number_field("seatIndex"),
            },
            "join_table_success" => TableEvent::Seated,
            "game_ended" => TableEvent::GameEnded(text_field("message")),
            "error" => TableEvent::Error(text_field("error")),
            _ => TableEvent::Other(kind),
        })
    }
}

/// Build an outgoing WebSocket frame.
pub fn frame(kind: &str, payload: Value) -> String {
    serde_json::json!({
        "type": kind,
        "payload": payload,
        "timestamp": js_sys::Date::now() as u64,
    })
    .to_string()
}
