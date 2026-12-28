// Wire format of the serverless backend's table protocol.
//
// REST payloads and WebSocket messages are camelCase JSON. Every WebSocket
// frame, in both directions, is `{ "type": string, "payload": object,
// "timestamp": number }`.
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::services::tournament_service::Tournament;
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
    /// The hand's id; sent back as `expectedGameId` with each action.
    #[serde(default)]
    pub game_id: Option<String>,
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
    /// Number of the hand at this table (newer servers only).
    #[serde(default)]
    pub hand_number: Option<f64>,
    /// When the turn of `current_player` runs out, in epoch milliseconds
    /// (newer servers only; they fold the player automatically then).
    #[serde(default)]
    pub deadline: Option<f64>,
    /// The smallest raise the server accepts, on top of `current_bet`.
    #[serde(default)]
    pub min_raise: Option<f64>,
}

impl PlayerDto {
    /// The backend marks a player whose socket closed as "disconnected" and
    /// rejects their actions until the status is restored. Every other status
    /// ("active", "waiting" for the next hand, "sitting_out", ...) is a
    /// connected player.
    pub fn is_active(&self) -> bool {
        self.status != "disconnected"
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
    /// The hand in progress, as far as a lookup shows it (no hole cards).
    #[serde(default, deserialize_with = "lenient_game")]
    pub game_state: Option<GameStateDto>,
    /// Present on newer servers only.
    #[serde(default)]
    pub hand_number: Option<f64>,
    /// The event this table belongs to, when it is a tournament table.
    #[serde(default, deserialize_with = "lenient_tournament")]
    pub tournament: Option<Tournament>,
    /// Which of the tournament's tables this state describes (from one).
    #[serde(default)]
    pub table_number: Option<u32>,
}

fn lenient_tournament<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Tournament>, D::Error> {
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

/// The tournament part of a table state: the event and which of its tables
/// the state describes. Both absent at a cash table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TourneyInfo {
    pub tournament: Option<Box<Tournament>>,
    pub table_number: Option<u32>,
    /// (player id, username) pairs the event names: see `tournament_names`.
    pub names: Vec<(String, String)>,
}

/// The usernames a tournament object carries: `entrantDetails[] {id,
/// username}` and `finishes[] {playerId, username}`. Older servers send
/// neither, and older records may lack some.
pub fn tournament_names(tournament: &Value) -> Vec<(String, String)> {
    let pairs = |list: &str, id_key: &str| -> Vec<(String, String)> {
        tournament
            .get(list)
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let id = row.get(id_key)?.as_str()?;
                        let name = row.get("username")?.as_str()?;
                        (!id.is_empty() && !name.trim().is_empty()).then(|| (id.to_string(), name.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut names = pairs("entrantDetails", "id");
    names.extend(pairs("finishes", "playerId"));
    names
}

impl TourneyInfo {
    fn from_state(state: &Value) -> TourneyInfo {
        TourneyInfo {
            tournament: state
                .get("tournament")
                .filter(|value| value.is_object())
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok())
                .map(Box::new),
            table_number: table_number(state),
            names: state.get("tournament").map(tournament_names).unwrap_or_default(),
        }
    }
}

fn table_number(payload: &Value) -> Option<u32> {
    payload.get("tableNumber").and_then(Value::as_u64).map(|n| n as u32)
}

/// A game state that does not parse counts as no game state.
fn lenient_game<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<GameStateDto>, D::Error> {
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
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
    /// The pots of the hand and who was awarded what (`pots`), main pot first.
    pub pots: Vec<PotDto>,
    /// Uncalled bets handed back: (player id, amount).
    pub refunds: Vec<(String, i64)>,
    /// The final board, when the message carries it (`communityCards`).
    pub community_cards: Vec<CardDto>,
    /// The tournament table the hand was played at (`tableNumber`).
    pub table_number: Option<u32>,
    /// The hand's id (`gameId`): what the hand-history page is opened with.
    pub game_id: Option<String>,
}

/// One pot of a finished hand.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PotDto {
    pub amount: i64,
    /// (player id, amount) for each player paid from this pot.
    pub awards: Vec<(String, i64)>,
}

fn id_amounts(list: Option<&Value>) -> Vec<(String, i64)> {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((first_str(entry, ID_KEYS)?, first_number(entry, &["amount"])?)))
        .collect()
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
    /// - `showdown: [{playerId, cards}]`, `pots: [{amount, awards: [{playerId,
    ///   amount}]}]`, `refunds: [{playerId, amount}]` and `communityCards`,
    ///   as sent by the current server's `hand_complete`.
    /// - `pot`/`totalPot`/`potAmount`, and `message`/`description`.
    /// The same fields are also looked for one level down, under `result`.
    pub fn from_payload(payload: &Value) -> HandResultDto {
        let mut result = HandResultDto {
            table_number: table_number(payload),
            game_id: payload.get("gameId").and_then(Value::as_str).map(str::to_string),
            ..HandResultDto::default()
        };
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
            for list in ["showdown", "players", "hands", "showdownHands", "playerHands", "revealedHands"] {
                for entry in source.get(list).and_then(Value::as_array).into_iter().flatten() {
                    result.reveal_from(entry);
                }
            }
            if result.pots.is_empty() {
                result.pots = source
                    .get("pots")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|pot| {
                        Some(PotDto {
                            amount: first_number(pot, &["amount"])?,
                            awards: id_amounts(pot.get("awards")),
                        })
                    })
                    .collect();
            }
            if result.refunds.is_empty() {
                result.refunds = id_amounts(source.get("refunds"));
            }
            if result.community_cards.is_empty() {
                result.community_cards = source
                    .get("communityCards")
                    .cloned()
                    .and_then(|cards| serde_json::from_value(cards).ok())
                    .unwrap_or_default();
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
    "seat_availability_update",
    "seat_availability_bulk",
    "spectator_count_update",
    "wallet_balance_update",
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
        /// The state names a hand number, which only newer servers do.
        numbered: bool,
        tourney: TourneyInfo,
    },
    /// Reply to `request_state_sync`: the same data as `TableState`, but without the
    /// dealer and blind ids.
    Synced {
        players: Vec<PlayerDto>,
        game: Option<GameStateDto>,
        tourney: TourneyInfo,
    },
    /// The tournament is over (`tournament_complete`): the final event with
    /// every finishing place and prize.
    TournamentComplete(Box<Tournament>, Vec<(String, String)>),
    GameStarted,
    HoleCards(Vec<CardDto>),
    PlayerActed {
        player_id: String,
        username: String,
        action: String,
        amount: Option<i64>,
        /// The server acted for the player (their time ran out).
        automatic: bool,
    },
    Chat {
        username: String,
        message: String,
    },
    /// We left our seat; the payload carries what is needed to sit back down.
    StoodUp {
        chip_count: i64,
        seat_index: Option<i64>,
        /// The server paid the stack back into the wallet (newer servers).
        cashed_out: bool,
    },
    /// Somebody's seat was given up (`player_stood_up`).
    SeatFreed {
        player_id: String,
        chip_count: i64,
        /// Tournament table the seat was at; these reach every table.
        table_number: Option<u32>,
    },
    /// The table answered a heartbeat (or the literal `ping` of a hidden
    /// tab, with the literal `pong`).
    HeartbeatAck,
    /// The table's revision as stamped on the frame that follows
    /// (`stateVersion`, or `currentVersion` on a sync reply).
    Version(u64),
    /// Reply to a compact `request_state_sync` naming the revision we hold:
    /// nothing changed since the last full reply on this socket.
    SyncUnchanged,
    /// Our action named an older revision or hand than the table's
    /// (`error` with code `RESYNC_REQUIRED`); it was not applied.
    ResyncRequired,
    Seated,
    /// A player's connection or seat changed (`player_state_transition`).
    /// The server does not always follow this with a table state.
    RosterChanged,
    /// Our own action was accepted; with our stack after it, when given.
    ActionAccepted(Option<i64>),
    GameEnded(String),
    /// The server announced how a hand ended (see `HandResultDto`).
    HandResult(HandResultDto),
    Error(String),
    /// The socket closed (code, reason).
    Closed(u16, String),
    Other(String),
}

impl TableEvent {
    /// A text frame from the table: the revision stamped on it, if any, and
    /// the event. The keep-alive answer `pong` is not JSON and is handled
    /// before any parsing.
    pub fn parse_frame(text: &str) -> (Option<u64>, Option<TableEvent>) {
        if text == "pong" {
            return (None, Some(TableEvent::HeartbeatAck));
        }
        let Ok(frame) = serde_json::from_str::<Value>(text) else { return (None, None) };
        let version = frame.get("payload").and_then(|payload| {
            payload
                .get("currentVersion")
                .or_else(|| payload.get("stateVersion"))
                .and_then(Value::as_u64)
        });
        (version, Self::parse_value(frame))
    }

    fn parse_value(frame: Value) -> Option<TableEvent> {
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
                numbered: payload.get("handNumber").is_some(),
                tourney: TourneyInfo::from_state(&payload),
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
                    let unchanged = payload.pointer("/syncResult/type").and_then(Value::as_str) == Some("unchanged");
                    return Some(if unchanged { TableEvent::SyncUnchanged } else { TableEvent::Other(kind) });
                };
                TableEvent::Synced {
                    tourney: TourneyInfo::from_state(table),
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
                automatic: payload.get("automatic").and_then(Value::as_bool).unwrap_or(false),
            },
            "chat_message" => TableEvent::Chat {
                username: text_field("username"),
                message: text_field("message"),
            },
            "stand_up_success" => TableEvent::StoodUp {
                chip_count: number_field("chipCount").unwrap_or(0),
                seat_index: number_field("seatIndex"),
                cashed_out: payload.get("cashedOut").is_some(),
            },
            "player_stood_up" => TableEvent::SeatFreed {
                player_id: text_field("playerId"),
                chip_count: number_field("chipCount").unwrap_or(0),
                table_number: table_number(&payload),
            },
            "tournament_complete" => match serde_json::from_value::<Tournament>(payload.clone()) {
                Ok(tournament) => TableEvent::TournamentComplete(Box::new(tournament), tournament_names(&payload)),
                Err(_) => {
                    log_unhandled(&kind, &payload);
                    TableEvent::Other(kind)
                }
            },
            "heartbeat_ack" => TableEvent::HeartbeatAck,
            "join_table_success" => TableEvent::Seated,
            "action_success" => TableEvent::ActionAccepted(number_field("newChipCount")),
            "player_state_transition" => TableEvent::RosterChanged,
            "game_ended" => TableEvent::GameEnded(text_field("message")),
            "error" if payload.get("code").and_then(Value::as_str) == Some("RESYNC_REQUIRED") => {
                TableEvent::ResyncRequired
            }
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
