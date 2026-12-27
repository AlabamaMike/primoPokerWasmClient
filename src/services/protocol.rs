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

    /// Rank as a number, 2..=14 (ace high). 0 when the rank is not recognised.
    pub fn rank_value(&self) -> u8 {
        match self.rank.as_str() {
            "A" => 14,
            "K" => 13,
            "Q" => 12,
            "J" => 11,
            "T" => 10,
            other => other.parse::<u8>().ok().filter(|n| (2..=10).contains(n)).unwrap_or(0),
        }
    }

    /// Spoken name, e.g. "King of spades".
    pub fn spoken(&self) -> String {
        let rank = match self.rank.as_str() {
            "A" => "Ace",
            "K" => "King",
            "Q" => "Queen",
            "J" => "Jack",
            other => other,
        };
        format!("{} of {}", rank, self.suit)
    }

    /// Compact text form, e.g. "K♠".
    pub fn short(&self) -> String {
        format!("{}{}", self.rank, self.suit_symbol())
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
    pub has_acted: bool,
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

impl PlayerDto {
    /// The backend marks a player whose socket closed as "disconnected" and
    /// rejects their actions until the status is restored.
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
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

/// One winner named by a hand-result message.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WinnerDto {
    pub player_id: String,
    pub username: String,
    pub amount: Option<i64>,
    /// The winning hand in words, when the server describes it.
    pub hand: Option<String>,
}

/// The outcome of a hand as announced by the server.
///
/// The backend this client was written against announces nothing (its
/// showdown is a stub), so there is no fixed format to follow. This is read
/// leniently from any message whose type looks like a hand result; see
/// `HandResultDto::from_payload` for the shapes that are understood.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HandResultDto {
    pub winners: Vec<WinnerDto>,
    /// Hole cards shown at showdown: (player id, cards).
    pub revealed: Vec<(String, Vec<CardDto>)>,
    pub pot: Option<i64>,
    pub message: Option<String>,
}

fn first_str(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn first_number(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_f64))
        .map(|n| n as i64)
}

fn first_array<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Vec<Value>> {
    keys.iter().find_map(|key| value.get(*key).and_then(Value::as_array))
}

const ID_KEYS: &[&str] = &["playerId", "id", "player_id", "userId"];
const NAME_KEYS: &[&str] = &["username", "name", "playerName"];

impl HandResultDto {
    /// True for message types that plausibly carry the outcome of a hand.
    pub fn is_result_type(kind: &str) -> bool {
        ["winner", "showdown", "hand_complete", "hand_result", "hand_end", "pot_award", "hand_finished"]
            .iter()
            .any(|needle| kind.contains(needle))
    }

    /// Understood, all optional:
    /// - `winners: [..]` or `winner: ..`, each a player id string or an
    ///   object with an id (`playerId`/`id`), `username`/`name`, an amount
    ///   (`amount`/`winAmount`/`winnings`/`amountWon`/`potAmount`/`share`)
    ///   and a hand (`hand`/`handRank`/`handDescription`/`handName`/
    ///   `description`, a string or an object with `description`/`name`).
    /// - shown cards in `players`/`hands`/`showdownHands`/`playerHands`:
    ///   objects with an id and `holeCards`/`cards`/`hand` as a card array;
    ///   winners that carry cards count too.
    /// - `pot`/`totalPot`/`potAmount`, and `message`/`description`.
    /// The same fields are also looked for one level down, under `result`.
    pub fn from_payload(payload: &Value) -> HandResultDto {
        let mut result = HandResultDto::default();
        let nested = payload.get("result").filter(|value| value.is_object());
        for source in std::iter::once(payload).chain(nested) {
            let mut winners: Vec<&Value> = first_array(source, &["winners", "potWinners", "handWinners"])
                .map(|list| list.iter().collect())
                .unwrap_or_default();
            if let Some(single) = source.get("winner").filter(|value| !value.is_null()) {
                winners.push(single);
            }
            for winner in winners {
                let parsed = match winner {
                    Value::String(id) => WinnerDto { player_id: id.clone(), ..WinnerDto::default() },
                    Value::Object(_) => WinnerDto {
                        player_id: first_str(winner, ID_KEYS).unwrap_or_default(),
                        username: first_str(winner, NAME_KEYS).unwrap_or_default(),
                        amount: first_number(
                            winner,
                            &["amount", "winAmount", "winnings", "amountWon", "potAmount", "share", "chipsWon"],
                        ),
                        hand: ["hand", "handRank", "handDescription", "handName", "description"]
                            .iter()
                            .find_map(|key| match winner.get(*key) {
                                Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
                                Some(object @ Value::Object(_)) => {
                                    first_str(object, &["description", "name", "rank", "type"])
                                }
                                _ => None,
                            }),
                    },
                    _ => continue,
                };
                if (!parsed.player_id.is_empty() || !parsed.username.is_empty())
                    && !result.winners.contains(&parsed)
                {
                    result.winners.push(parsed);
                }
                result.reveal_from(winner);
            }
            for list in ["players", "hands", "showdownHands", "playerHands", "revealedHands"] {
                for entry in source.get(list).and_then(Value::as_array).into_iter().flatten() {
                    result.reveal_from(entry);
                }
            }
            result.pot = result.pot.or_else(|| first_number(source, &["pot", "totalPot", "potAmount"]));
            result.message = result.message.take().or_else(|| first_str(source, &["message", "description"]));
        }
        result
    }

    fn reveal_from(&mut self, entry: &Value) {
        let Some(id) = first_str(entry, ID_KEYS) else { return };
        let cards: Vec<CardDto> = ["holeCards", "cards", "hand"]
            .iter()
            .find_map(|key| entry.get(*key).filter(|value| value.is_array()))
            .and_then(|cards| serde_json::from_value(cards.clone()).ok())
            .unwrap_or_default();
        if !cards.is_empty() && !self.revealed.iter().any(|(known, _)| *known == id) {
            self.revealed.push((id, cards));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.winners.is_empty() && self.revealed.is_empty() && self.message.is_none()
    }
}

/// Message types the table sends that the table page has no use for.
const IGNORED_TYPES: &[&str] = &[
    "heartbeat_ack",
    "seat_availability_update",
    "seat_availability_bulk",
    "spectator_count_update",
    "wallet_balance_update",
    "player_stood_up",
    "leave_table_success",
    "state_sync_response",
];

/// Messages pushed by the table over the WebSocket.
#[derive(Debug, Clone, PartialEq)]
pub enum TableEvent {
    /// The socket is open and the table accepted us.
    Connected,
    TableState {
        players: Vec<PlayerDto>,
        game: Option<GameStateDto>,
    },
    /// Reply to `request_state_sync`: the same data as `TableState`, but without the
    /// dealer and blind ids.
    Synced {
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
    /// A player's connection or seat changed (`player_state_transition`).
    /// The server does not always follow this with a table state.
    RosterChanged,
    /// Our own action was accepted.
    ActionAccepted,
    GameEnded(String),
    /// The server announced how a hand ended (see `HandResultDto`).
    HandResult(HandResultDto),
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
            "state_sync_response" => {
                // Two different replies share this type; only the one that
                // carries `tableState` is useful to the table page.
                let Some(table) = payload.get("tableState") else {
                    return Some(TableEvent::Other(kind));
                };
                TableEvent::Synced {
                    players: serde_json::from_value(
                        table.get("players").cloned().unwrap_or(Value::Null),
                    )
                    .unwrap_or_default(),
                    game: table
                        .get("gameState")
                        .cloned()
                        .and_then(|game| serde_json::from_value(game).ok()),
                }
            }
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
            "action_success" => TableEvent::ActionAccepted,
            "player_state_transition" => TableEvent::RosterChanged,
            "game_ended" => TableEvent::GameEnded(text_field("message")),
            "error" => TableEvent::Error(text_field("error")),
            _ if HandResultDto::is_result_type(&kind) => {
                let result = HandResultDto::from_payload(&payload);
                if result.is_empty() {
                    log_unhandled(&kind, &payload);
                    TableEvent::Other(kind)
                } else {
                    TableEvent::HandResult(result)
                }
            }
            _ => {
                if !IGNORED_TYPES.contains(&kind.as_str()) {
                    log_unhandled(&kind, &payload);
                }
                TableEvent::Other(kind)
            }
        })
    }
}

/// Note a message type this client does not understand in the browser console
/// (debug level), so new server messages are easy to spot.
fn log_unhandled(kind: &str, payload: &Value) {
    web_sys::console::debug_1(
        &format!("[table] unhandled message type \"{}\": {}", kind, payload).into(),
    );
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
