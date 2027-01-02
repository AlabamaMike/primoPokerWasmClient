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
    /// Whether sitting down needs the table's password (Phase 8E.1).
    /// `isPrivate` only says the table is not listed publicly: club and
    /// community rooms are private and go by membership. Absent from an
    /// older server, where `isPrivate` was the only hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_password: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl TableConfig {
    /// Whether the seat form asks for the table's password: what the
    /// server says (`requiresPassword`), or `isPrivate` on an older one.
    pub fn needs_password(&self) -> bool {
        self.requires_password.unwrap_or(self.is_private)
    }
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
    /// Moved here from another table and not connected yet: the seat and
    /// stack are reserved, and the player gets no cards and posts no blinds
    /// until their socket arrives (or the 30 second grace runs out).
    #[serde(default)]
    pub awaiting_arrival: bool,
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
    /// The private club this game belongs to. Such a game is only ever
    /// described to the club's active members (anyone else gets 404).
    #[serde(default)]
    pub club_id: Option<String>,
    /// The community game (Phase 8D) this table is: its id, which is the
    /// table's own. Described to the group's members only (404 otherwise).
    #[serde(default)]
    pub community_id: Option<String>,
}

/// Plain `Event` on `window` (no detail): a hand just finished at a table
/// this page is seated at or watching. Fired once per hand. The hand can
/// take a moment to appear in history, activity and the replay.
pub const HAND_COMPLETE_EVENT: &str = "primo-hand-complete";

/// The hand and the commitment to its deal that a table frame carries,
/// wherever it puts them: the payload itself (`game_started`,
/// `hand_complete`), its `gameState` (every table state), or the
/// `gameState` of a `tableState` (sync and spectator replies).
pub fn deal_in(frame: &Value) -> Option<(String, String)> {
    let payload = frame.get("payload")?;
    let at = |value: &Value| {
        let commitment = value.get("dealCommitment")?.as_str()?;
        let game_id = value.get("gameId")?.as_str()?;
        (!game_id.is_empty() && !commitment.is_empty()).then(|| (game_id.to_string(), commitment.to_string()))
    };
    at(payload)
        .or_else(|| payload.get("gameState").and_then(at))
        .or_else(|| payload.pointer("/tableState/gameState").and_then(at))
}

/// The public picture of a community game for an unseated viewer
/// (`spectator_briefing`): no cards and no action log are in it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Briefing {
    /// The table this socket follows (from one).
    pub table_number: u32,
    pub boards: Vec<BriefingBoard>,
    /// Up to five finished hands, newest first.
    pub recent: Vec<BriefingHand>,
    /// The sides of a club challenge, leading side first; empty otherwise.
    pub standings: Vec<BriefingStanding>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BriefingBoard {
    pub table_number: u32,
    pub pot: i64,
    pub phase: String,
    /// (player id, username, chips, seat index from zero).
    pub seats: Vec<(String, String, i64, Option<i64>)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BriefingHand {
    pub game_id: String,
    pub table_number: u32,
    /// (player id, chips awarded).
    pub winners: Vec<(String, i64)>,
}

/// One side of a club challenge in the briefing's standings.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BriefingStanding {
    pub club_id: String,
    pub entrants: i64,
    pub points: i64,
    /// Tournament chips won as prizes by this side's players.
    pub prizes: i64,
}

impl Briefing {
    pub fn from_payload(payload: &Value) -> Briefing {
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let whole = |value: &Value, key: &str| value.get(key).and_then(Value::as_f64).map(|n| n as i64);
        let list = |value: &Value, key: &str| value.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        Briefing {
            table_number: whole(payload, "tableNumber").unwrap_or(1).max(1) as u32,
            boards: list(payload, "boards")
                .iter()
                .map(|board| BriefingBoard {
                    table_number: whole(board, "tableNumber").unwrap_or(1).max(1) as u32,
                    pot: whole(board, "pot").unwrap_or(0),
                    phase: text(board, "phase"),
                    seats: list(board, "seats")
                        .iter()
                        .map(|seat| (text(seat, "id"), text(seat, "username"), whole(seat, "chips").unwrap_or(0), whole(seat, "seat")))
                        .collect(),
                })
                .collect(),
            recent: list(payload, "recent")
                .iter()
                .map(|hand| BriefingHand {
                    game_id: text(hand, "gameId"),
                    table_number: whole(hand, "tableNumber").unwrap_or(1).max(1) as u32,
                    winners: list(hand, "winners").iter().map(|winner| (text(winner, "playerId"), whole(winner, "amount").unwrap_or(0))).collect(),
                })
                .collect(),
            standings: list(payload, "standings")
                .iter()
                .map(|row| BriefingStanding {
                    club_id: text(row, "clubId"),
                    entrants: whole(row, "entrants").unwrap_or(0),
                    points: whole(row, "points").unwrap_or(0),
                    prizes: whole(row, "prizes").unwrap_or(0),
                })
                .collect(),
        }
    }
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

/// What a full private state reply says about whose it is. After a
/// reconnect nothing may be acted on before this matches the player, the
/// table and the seat the page believes it has.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncProof {
    /// `tableState.tableId`.
    pub table_id: Option<String>,
    /// `playerData.id`: the seated player this private state was made for.
    pub player_id: Option<String>,
    /// `isPlayer`: the server counts us as seated.
    pub is_player: Option<bool>,
}

impl SyncProof {
    /// The reply names another table or another player: none of its
    /// frame may be applied.
    pub fn foreign(&self, table_id: &str, player_id: &str) -> bool {
        self.table_id.as_deref().is_some_and(|id| id != table_id)
            || self.player_id.as_deref().is_some_and(|id| id != player_id)
    }

    /// The reply names the signed-in player AND the expected table AND
    /// says the player is seated. A member the server left out proves
    /// nothing: a spectator's or an incomplete reply enables no action.
    pub fn proves(&self, table_id: &str, player_id: &str) -> bool {
        self.table_id.as_deref() == Some(table_id)
            && self.player_id.as_deref() == Some(player_id)
            && self.is_player == Some(true)
    }
}

/// What the socket does with one frame, decided before any part of it is
/// passed on.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncCheck {
    /// Not a full state reply: nothing to check.
    NotASync,
    /// A full state reply for another player or table: drop the frame.
    Foreign,
    /// A full state reply that is not someone else's, with what it proves.
    Proof(SyncProof),
}

pub fn check_sync(text: &str, table_id: &str, player_id: &str) -> SyncCheck {
    match sync_proof(text) {
        None => SyncCheck::NotASync,
        Some(proof) if proof.foreign(table_id, player_id) => SyncCheck::Foreign,
        Some(proof) => SyncCheck::Proof(proof),
    }
}

/// The proof carried by a full `state_sync_response` frame (`None` for
/// every other frame, and for the "unchanged" reply, which carries none).
pub fn sync_proof(text: &str) -> Option<SyncProof> {
    if !text.contains("state_sync_response") {
        return None;
    }
    let frame: Value = serde_json::from_str(text).ok()?;
    if frame.get("type").and_then(Value::as_str) != Some("state_sync_response") {
        return None;
    }
    let payload = frame.get("payload")?;
    let table = payload.get("tableState")?;
    Some(SyncProof {
        table_id: table.get("tableId").and_then(Value::as_str).map(str::to_string),
        player_id: payload.pointer("/playerData/id").and_then(Value::as_str).map(str::to_string),
        is_player: payload.get("isPlayer").and_then(Value::as_bool),
    })
}

/// Why the table closed (or refused) the socket, from the close code and
/// reason alone. The table says more in the frame before some of these
/// (`account_restricted`, `club_access_revoked`, `error` with a code), and
/// that frame decides when it arrived; this is for when it was lost. A bare
/// 4003 or a 1006 says nothing about the account and is `Other`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CloseCause {
    /// 4008: a fifth connection for one player.
    ConnectionLimit,
    /// 4000 "INVALID_TABLE_NUMBER": the socket URL named a table (`&table=N`)
    /// the event does not have.
    UnknownBoard,
    /// 4003 "Club access revoked" or "Community access revoked".
    ClubRevoked,
    /// 4003 "Account restricted".
    AccountRestricted,
    /// 4003 "Session expired".
    SessionExpired,
    /// 1000 "Table closed": a club manager closed the empty table.
    TableClosed,
    /// 1000 "Club event ended".
    EventEnded,
    Other,
}

impl CloseCause {
    pub fn of(code: u16, reason: &str) -> CloseCause {
        let reason = reason.trim().to_ascii_lowercase();
        match (code, reason.as_str()) {
            (4008, _) => CloseCause::ConnectionLimit,
            (4000, "invalid_table_number") => CloseCause::UnknownBoard,
            // (A community game says "Community access revoked" since
            // Phase 8E.1; it said the club's words before.)
            (_, "club access revoked") | (_, "community access revoked") => CloseCause::ClubRevoked,
            (_, "account restricted") => CloseCause::AccountRestricted,
            (4003, "session expired") => CloseCause::SessionExpired,
            (1000, "table closed") => CloseCause::TableClosed,
            (1000, "club event ended") => CloseCause::EventEnded,
            _ => CloseCause::Other,
        }
    }
}

/// Why the table refuses this connection or ends this session: the `code`
/// of the `error` frame the table sends before it closes the socket (with
/// `browser=1`), or, when that frame was lost, the close code with its
/// reason. None of these is answered by simply connecting again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `AUTH_REQUIRED`, close 4001: the token was not accepted.
    AuthRequired,
    /// `TABLE_UNAVAILABLE`, close 4000: no such table, or one this player
    /// may not open (the server does not say which).
    TableUnavailable,
    /// `TOURNAMENT_CLOSED`, close 4000: a finished club tournament, said to
    /// the club's members only.
    TournamentClosed,
    /// `SESSION_REVOKED`, close 4003: this session was signed out (here or
    /// from another device, or by a password reset).
    SessionRevoked,
    /// `TOKEN_EXPIRED`, close 4003: the session ran out; a refresh may
    /// renew it.
    TokenExpired,
}

impl Refusal {
    pub fn of_code(code: &str) -> Option<Refusal> {
        Some(match code {
            "AUTH_REQUIRED" => Refusal::AuthRequired,
            "TABLE_UNAVAILABLE" => Refusal::TableUnavailable,
            "TOURNAMENT_CLOSED" => Refusal::TournamentClosed,
            "SESSION_REVOKED" => Refusal::SessionRevoked,
            "TOKEN_EXPIRED" => Refusal::TokenExpired,
            _ => return None,
        })
    }

    /// From a close alone (the frame before it was lost). A bare 4003, 4000
    /// or 4001 without its reason says nothing and is `None`: the caller
    /// then checks the sign-in and the table before connecting again.
    pub fn of_close(code: u16, reason: &str) -> Option<Refusal> {
        let reason = reason.trim().to_ascii_lowercase();
        Some(match (code, reason.as_str()) {
            (4001, "auth_required") => Refusal::AuthRequired,
            (4000, "table_unavailable") => Refusal::TableUnavailable,
            (4000, "tournament_closed") => Refusal::TournamentClosed,
            (4003, "session revoked") => Refusal::SessionRevoked,
            _ => return None,
        })
    }
}

/// The launch-control and seat-priority codes a table can answer a sit,
/// buy-in, rebuy or chat with (HTTP `error.code` or an `error` frame).
pub const GATE_CODES: [&str; 5] = ["MAINTENANCE", "FINANCIAL_FREEZE", "PLAYER_CAPACITY", "FEATURE_DISABLED", "SEAT_HELD"];

/// When a staff mute of our chat ends (`CHAT_MUTED`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MuteEnd {
    /// An older server: "Chat muted" with no code and no expiry.
    Unknown,
    /// `expiresAt: null`: until the staff lift it.
    Indefinite,
    /// `expiresAt`, Unix milliseconds.
    At(f64),
}

/// Why the table did not deliver our chat message (`error.payload.code`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChatRefusal {
    /// `CHAT_FILTERED`: the content was rejected (a link, abuse).
    Filtered,
    /// `CHAT_RATE_LIMITED`: more than five in ten seconds on this socket;
    /// `retryAfter` seconds until the window ends.
    RateLimited { retry_after: Option<u64> },
    /// `CHAT_MUTED`: a staff mute.
    Muted(MuteEnd),
    /// `SPECTATOR_CHAT_DISABLED`: we have no seat and a hand (or the
    /// tournament) is running.
    SpectatorsOff,
    /// "Chat blocked" without a code (older servers): filter or rate limit.
    Blocked,
}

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
    /// Whose state a full `state_sync_response` is: handed on just before
    /// its `Synced` (see `sync_proof`).
    SyncProof(SyncProof),
    /// A full state reply that names another player or table. Nothing of
    /// that frame was passed on (no version, no deal receipt, no state).
    SyncRejected,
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
    /// Our chat message was not delivered.
    ChatRefused(ChatRefusal),
    /// This is a fifth connection for one player (`CONNECTION_LIMIT`); the
    /// table closes it with 4008 next. Seconds to wait before trying again.
    ConnectionLimit { retry_after: Option<u64> },
    /// `spectate_table` named a table the event does not have
    /// (`INVALID_TABLE_NUMBER`); the socket stays where it was.
    UnknownBoard,
    /// Reply to `spectate_table`: the state of the table now followed.
    SpectatorJoined {
        players: Vec<PlayerDto>,
        game: Option<GameStateDto>,
        tourney: TourneyInfo,
    },
    /// We were moved to another tournament table (`tournament_moved`).
    TournamentMoved { from_table: Option<u32>, to_table: u32 },
    /// A player is out of the tournament (`tournament_eliminated`; the
    /// server sends it to that player's own sockets only).
    TournamentEliminated { player_id: String, place: u32, prize: i64 },
    /// The account was suspended or banned (`account_restricted`); the
    /// table closes the socket with 4003 "Account restricted" next.
    /// `kind` is "ban" or "suspension"; `expires_at` Unix milliseconds.
    AccountRestricted { kind: String, expires_at: Option<f64> },
    /// We are no longer an active member of the club this game belongs to
    /// (`club_access_revoked`); the table closes the socket with 4003
    /// "Club access revoked" next.
    ClubAccessRevoked,
    /// The same for a community game (`community_access_revoked`): our
    /// place in its group ended. The close is 4003 with the same reason.
    CommunityAccessRevoked,
    /// `SPECTATOR_ONLY`: our role in this community game is viewer, so a
    /// seat cannot be reserved or bought.
    WatchOnly,
    /// Reply to `spectator_briefing` (an unseated viewer of a community
    /// game asked for the public picture).
    Briefing(Briefing),
    /// A table frame named a hand and the commitment to its deal
    /// (`dealCommitment`, Phase 8B). Emitted before the frame's own event.
    Deal { game_id: String, commitment: String },
    /// The table refuses this connection or ended this session (an `error`
    /// frame with one of the `Refusal` codes); the close follows.
    Refused(Refusal),
    /// `service_status`: the public launch status changed (maintenance
    /// scheduled, started or over, a feature switched, a freeze). The
    /// whole frame, for `status_service::note_frame`.
    ServiceStatus(Value),
    /// An `error` frame with one of `GATE_CODES`: what we just asked for
    /// (a seat, chips, a chat line) is refused for now. `message` is the
    /// server's own text (for `MAINTENANCE`, the staff's message).
    Gated { code: String, message: String },
    /// `table_moved`, on the socket of the table we were moved FROM: our
    /// seat and stack are now at `table_id` (cash consolidation, with the
    /// player's earlier consent).
    TableMoved { source_table_id: String, table_id: String, seat_index: Option<i64> },
    /// The socket closed (code, reason).
    Closed(u16, String),
    Other(String),
}

impl TableEvent {
    /// A text frame from the table: the revision stamped on it, if any, and
    /// the event. The keep-alive answer `pong` is not JSON and is handled
    /// before any parsing.
    pub fn parse_frame(text: &str) -> (Option<u64>, Option<TableEvent>) {
        let (version, _, event) = Self::parse_frame_with_deal(text);
        (version, event)
    }

    /// `parse_frame`, and the deal receipt the frame carries (see
    /// `deal_in`) as a `Deal` event to be handed on first.
    pub fn parse_frame_with_deal(text: &str) -> (Option<u64>, Option<TableEvent>, Option<TableEvent>) {
        if text == "pong" {
            return (None, None, Some(TableEvent::HeartbeatAck));
        }
        let Ok(frame) = serde_json::from_str::<Value>(text) else { return (None, None, None) };
        let deal = deal_in(&frame).map(|(game_id, commitment)| TableEvent::Deal { game_id, commitment });
        let version = frame.get("payload").and_then(|payload| {
            payload
                .get("currentVersion")
                .or_else(|| payload.get("stateVersion"))
                .and_then(Value::as_u64)
        });
        (version, deal, Self::parse_value(frame))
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
            "error" => Self::parse_error(&payload),
            "spectator_joined" => {
                let Some(table) = payload.get("tableState") else {
                    log_unhandled(&kind, &payload);
                    return Some(TableEvent::Other(kind));
                };
                TableEvent::SpectatorJoined {
                    tourney: TourneyInfo::from_state(table),
                    players: serde_json::from_value(table.get("players").cloned().unwrap_or(Value::Null))
                        .unwrap_or_default(),
                    game: table
                        .get("gameState")
                        .cloned()
                        .and_then(|game| serde_json::from_value(game).ok()),
                }
            }
            "service_status" => TableEvent::ServiceStatus(serde_json::json!({ "type": "service_status", "payload": payload })),
            "table_moved" if !text_field("tableId").is_empty() => TableEvent::TableMoved {
                source_table_id: text_field("sourceTableId"),
                table_id: text_field("tableId"),
                seat_index: number_field("seatIndex"),
            },
            "seat_unavailable" if payload.get("code").and_then(Value::as_str) == Some("SEAT_HELD") => TableEvent::Gated {
                code: "SEAT_HELD".to_string(),
                message: String::new(),
            },
            "tournament_moved" => match whole_number(&payload, "toTable") {
                Some(to_table) => TableEvent::TournamentMoved {
                    from_table: whole_number(&payload, "fromTable"),
                    to_table,
                },
                None => {
                    log_unhandled(&kind, &payload);
                    TableEvent::Other(kind)
                }
            },
            "tournament_eliminated" => match whole_number(&payload, "place") {
                Some(place) if !text_field("playerId").is_empty() => TableEvent::TournamentEliminated {
                    player_id: text_field("playerId"),
                    place,
                    prize: number_field("prize").unwrap_or(0),
                },
                _ => {
                    log_unhandled(&kind, &payload);
                    TableEvent::Other(kind)
                }
            },
            "club_access_revoked" => TableEvent::ClubAccessRevoked,
            "community_access_revoked" => TableEvent::CommunityAccessRevoked,
            "spectator_briefing" => TableEvent::Briefing(Briefing::from_payload(&payload)),
            "account_restricted" => TableEvent::AccountRestricted {
                kind: payload
                    .pointer("/restriction/type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                expires_at: payload.pointer("/restriction/expiresAt").and_then(Value::as_f64),
            },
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

impl TableEvent {
    /// An `error` frame. Newer servers say what kind in `payload.code`;
    /// the text in `payload.error` is the fallback for older ones.
    fn parse_error(payload: &Value) -> TableEvent {
        let text = payload.get("error").and_then(Value::as_str).unwrap_or_default();
        let retry_after = payload.get("retryAfter").and_then(Value::as_f64).map(|seconds| seconds.max(0.0).ceil() as u64);
        let code = payload.get("code").and_then(Value::as_str).unwrap_or_default();
        if let Some(refusal) = Refusal::of_code(code) {
            return TableEvent::Refused(refusal);
        }
        if GATE_CODES.contains(&code) {
            return TableEvent::Gated { code: code.to_string(), message: text.to_string() };
        }
        if code == "SPECTATOR_ONLY" {
            return TableEvent::WatchOnly;
        }
        if code == "SPECTATOR_REQUIRED" {
            // A briefing was asked for by someone seated, or at a table
            // that is not a community game: nothing to show, nothing wrong.
            return TableEvent::Other(code.to_string());
        }
        match code {
            "CHAT_FILTERED" => TableEvent::ChatRefused(ChatRefusal::Filtered),
            "CHAT_RATE_LIMITED" => TableEvent::ChatRefused(ChatRefusal::RateLimited { retry_after }),
            "CHAT_MUTED" => TableEvent::ChatRefused(ChatRefusal::Muted(
                match payload.get("expiresAt").and_then(Value::as_f64) {
                    Some(at) => MuteEnd::At(at),
                    None => MuteEnd::Indefinite,
                },
            )),
            "SPECTATOR_CHAT_DISABLED" => TableEvent::ChatRefused(ChatRefusal::SpectatorsOff),
            "CONNECTION_LIMIT" => TableEvent::ConnectionLimit { retry_after },
            "INVALID_TABLE_NUMBER" => TableEvent::UnknownBoard,
            _ if text.eq_ignore_ascii_case("chat muted") => TableEvent::ChatRefused(ChatRefusal::Muted(MuteEnd::Unknown)),
            _ if text.eq_ignore_ascii_case("chat blocked") => TableEvent::ChatRefused(ChatRefusal::Blocked),
            _ => TableEvent::Error(text.to_string()),
        }
    }
}

/// A whole number of at least one (a table number, a place).
fn whole_number(payload: &Value, key: &str) -> Option<u32> {
    payload.get(key).and_then(Value::as_f64).filter(|n| *n >= 1.0 && n.fract() == 0.0).map(|n| n as u32)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_prompt_follows_requires_password() {
        // As sent on staging (be53aade199b).
        let community: TableConfig = serde_json::from_value(serde_json::json!({"id":"t","name":"pt home game","gameType":"texas_holdem","bettingStructure":"no_limit","gameFormat":"cash","maxPlayers":6,"minBuyIn":100,"maxBuyIn":500,"smallBlind":1,"bigBlind":2,"ante":0,"timeBank":30,"isPrivate":true,"requiresPassword":false})).unwrap();
        assert!(community.is_private && !community.needs_password());
        let locked: TableConfig = serde_json::from_value(serde_json::json!({"id":"t","name":"pt locked","gameType":"texas_holdem","maxPlayers":6,"minBuyIn":100,"maxBuyIn":500,"smallBlind":1,"bigBlind":2,"isPrivate":true,"requiresPassword":true})).unwrap();
        assert!(locked.needs_password());
        // An older server: `isPrivate` is the only hint.
        let older: TableConfig = serde_json::from_value(serde_json::json!({"id":"t","name":"pt old","gameType":"texas_holdem","maxPlayers":6,"minBuyIn":100,"maxBuyIn":500,"smallBlind":1,"bigBlind":2,"isPrivate":true})).unwrap();
        assert!(older.needs_password());
        assert_eq!(CloseCause::of(4003, "Community access revoked"), CloseCause::ClubRevoked);
        assert_eq!(HAND_COMPLETE_EVENT, "primo-hand-complete");
    }

    fn event(text: &str) -> TableEvent {
        TableEvent::parse_frame(text).1.expect("an event")
    }

    #[test]
    fn chat_refusals_are_told_apart_by_code() {
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Chat blocked","code":"CHAT_FILTERED","stateVersion":3}}"#),
            TableEvent::ChatRefused(ChatRefusal::Filtered)
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Chat blocked","code":"CHAT_RATE_LIMITED","retryAfter":9}}"#),
            TableEvent::ChatRefused(ChatRefusal::RateLimited { retry_after: Some(9) })
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Chat blocked","code":"SPECTATOR_CHAT_DISABLED"}}"#),
            TableEvent::ChatRefused(ChatRefusal::SpectatorsOff)
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Chat muted","code":"CHAT_MUTED","expiresAt":1800000000000}}"#),
            TableEvent::ChatRefused(ChatRefusal::Muted(MuteEnd::At(1_800_000_000_000.0)))
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Chat muted","code":"CHAT_MUTED","expiresAt":null}}"#),
            TableEvent::ChatRefused(ChatRefusal::Muted(MuteEnd::Indefinite))
        );
    }

    #[test]
    fn uncoded_chat_errors_fall_back_to_the_text() {
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Chat muted"}}"#),
            TableEvent::ChatRefused(ChatRefusal::Muted(MuteEnd::Unknown))
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"chat blocked"}}"#),
            TableEvent::ChatRefused(ChatRefusal::Blocked)
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Not your turn"}}"#),
            TableEvent::Error("Not your turn".to_string())
        );
        // An unknown code keeps the server's words.
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Stand up first","code":"SOMETHING_NEW"}}"#),
            TableEvent::Error("Stand up first".to_string())
        );
    }

    #[test]
    fn connection_limit_board_and_resync_codes() {
        let text = r#"{"type":"error","payload":{"error":"Too many connections for this seat","code":"CONNECTION_LIMIT","retryAfter":10,"stateVersion":28}}"#;
        assert_eq!(
            TableEvent::parse_frame(text),
            (Some(28), Some(TableEvent::ConnectionLimit { retry_after: Some(10) }))
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Unknown board","code":"INVALID_TABLE_NUMBER"}}"#),
            TableEvent::UnknownBoard
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"error":"Stale action","code":"RESYNC_REQUIRED","stateVersion":14}}"#),
            TableEvent::ResyncRequired
        );
    }

    #[test]
    fn tournament_move_and_elimination_frames() {
        assert_eq!(
            event(r#"{"type":"tournament_moved","payload":{"eventId":"e","round":3,"fromTable":3,"toTable":1,"stateVersion":113}}"#),
            TableEvent::TournamentMoved { from_table: Some(3), to_table: 1 }
        );
        assert_eq!(
            event(r#"{"type":"tournament_eliminated","payload":{"eventId":"e","round":4,"tableNumber":1,"playerId":"p7","place":3,"prize":140,"stateVersion":151}}"#),
            TableEvent::TournamentEliminated { player_id: "p7".to_string(), place: 3, prize: 140 }
        );
    }

    #[test]
    fn account_restricted_carries_type_and_expiry() {
        assert_eq!(
            event(r#"{"type":"account_restricted","payload":{"code":"ACCOUNT_RESTRICTED","appealPath":"/api/account/appeal","restriction":{"type":"suspension","expiresAt":1800000000000}}}"#),
            TableEvent::AccountRestricted { kind: "suspension".to_string(), expires_at: Some(1_800_000_000_000.0) }
        );
        assert_eq!(
            event(r#"{"type":"account_restricted","payload":{"code":"ACCOUNT_RESTRICTED","restriction":{"type":"ban","expiresAt":null}}}"#),
            TableEvent::AccountRestricted { kind: "ban".to_string(), expires_at: None }
        );
    }

    #[test]
    fn spectator_joined_carries_the_table_now_followed() {
        let text = r#"{"type":"spectator_joined","payload":{"tableId":"t","stateVersion":7,"tableState":{"tableNumber":3,"players":[{"id":"a","username":"ann","chipCount":900}],"gameState":null}}}"#;
        let (version, joined) = TableEvent::parse_frame(text);
        assert_eq!(version, Some(7));
        match joined {
            Some(TableEvent::SpectatorJoined { players, game, tourney }) => {
                assert_eq!(players.len(), 1);
                assert!(game.is_none());
                assert_eq!(tourney.table_number, Some(3));
            }
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn club_frames_and_snapshot() {
        assert_eq!(
            event(r#"{"type":"club_access_revoked","payload":{"clubId":"c1","stateVersion":10}}"#),
            TableEvent::ClubAccessRevoked
        );
        let snapshot: TableSnapshot = serde_json::from_str(
            r#"{"tableId":"t","clubId":"c1","config":{"id":"t","name":"pt club cash","gameType":"texas_holdem","maxPlayers":6,"minBuyIn":100,"maxBuyIn":1000,"smallBlind":5,"bigBlind":10,"isPrivate":true},"players":[],"gameState":null}"#,
        )
        .unwrap();
        assert_eq!(snapshot.club_id.as_deref(), Some("c1"));
        let public: TableSnapshot = serde_json::from_str(r#"{"tableId":"t","players":[]}"#).unwrap();
        assert_eq!(public.club_id, None);
    }

    #[test]
    fn a_refused_board_at_connect_is_read_from_the_frame() {
        // What a browser socket opened with `&table=9&browser=1` gets
        // before close 4000 (no `stateVersion`: no table was joined).
        assert_eq!(
            TableEvent::parse_frame(r#"{"type":"error","payload":{"code":"INVALID_TABLE_NUMBER","error":"Invalid table number"}}"#),
            (None, Some(TableEvent::UnknownBoard))
        );
    }

    #[test]
    fn close_causes_come_from_code_and_reason_never_from_a_bare_code() {
        assert_eq!(CloseCause::of(4008, "Too many connections for this seat"), CloseCause::ConnectionLimit);
        assert_eq!(CloseCause::of(4008, ""), CloseCause::ConnectionLimit);
        assert_eq!(CloseCause::of(4000, "INVALID_TABLE_NUMBER"), CloseCause::UnknownBoard);
        assert_eq!(CloseCause::of(4003, "Club access revoked"), CloseCause::ClubRevoked);
        assert_eq!(CloseCause::of(4003, "Account restricted"), CloseCause::AccountRestricted);
        assert_eq!(CloseCause::of(4003, "Session expired"), CloseCause::SessionExpired);
        assert_eq!(CloseCause::of(1000, "Table closed"), CloseCause::TableClosed);
        assert_eq!(CloseCause::of(1000, "Club event ended"), CloseCause::EventEnded);
        // Nothing is read into a code without its reason, or a lost close.
        assert_eq!(CloseCause::of(4003, ""), CloseCause::Other);
        assert_eq!(CloseCause::of(1006, ""), CloseCause::Other);
        assert_eq!(CloseCause::of(4000, ""), CloseCause::Other);
        assert_eq!(CloseCause::of(1000, ""), CloseCause::Other);
    }

    #[test]
    fn refusals_are_read_from_the_first_frame_or_the_close() {
        // As recorded on staging (release fb444c69569a), browser=1.
        for (frame, refusal) in [
            (r#"{"type":"error","payload":{"code":"AUTH_REQUIRED","error":"Authentication failed"}}"#, Refusal::AuthRequired),
            (r#"{"type":"error","payload":{"code":"TABLE_UNAVAILABLE","error":"Table unavailable"}}"#, Refusal::TableUnavailable),
            (r#"{"type":"error","payload":{"code":"TOURNAMENT_CLOSED","error":"Tournament closed"}}"#, Refusal::TournamentClosed),
            (r#"{"type":"error","payload":{"code":"SESSION_REVOKED","error":"Sign in again","stateVersion":11}}"#, Refusal::SessionRevoked),
            (r#"{"type":"error","payload":{"code":"TOKEN_EXPIRED","error":"Session expired"}}"#, Refusal::TokenExpired),
        ] {
            assert_eq!(event(frame), TableEvent::Refused(refusal));
        }
        assert_eq!(Refusal::of_close(4001, "AUTH_REQUIRED"), Some(Refusal::AuthRequired));
        assert_eq!(Refusal::of_close(4000, "TABLE_UNAVAILABLE"), Some(Refusal::TableUnavailable));
        assert_eq!(Refusal::of_close(4000, "TOURNAMENT_CLOSED"), Some(Refusal::TournamentClosed));
        assert_eq!(Refusal::of_close(4003, "Session revoked"), Some(Refusal::SessionRevoked));
        // A code without its reason, another table refusal, a lost close: nothing is assumed.
        for (code, reason) in [(4003, ""), (4000, ""), (4001, ""), (1006, ""), (4000, "INVALID_TABLE_NUMBER"), (4003, "Session expired"), (4003, "Account restricted")] {
            assert_eq!(Refusal::of_close(code, reason), None, "{} {:?}", code, reason);
        }
        // An ordinary error stays an error.
        assert_eq!(event(r#"{"type":"error","payload":{"error":"Not your turn"}}"#), TableEvent::Error("Not your turn".to_string()));
    }

    #[test]
    fn launch_frames_and_the_move_are_read() {
        let status = r#"{"type":"service_status","payload":{"revision":34,"registration":"open","serverTime":1800000000000,"financialFreeze":false,"features":{"tournaments":true,"transfers":true,"deposits":true,"chat":false,"newTables":true},"maintenance":null}}"#;
        match event(status) {
            TableEvent::ServiceStatus(frame) => assert_eq!(frame["payload"]["revision"], 34),
            other => panic!("{:?}", other),
        }
        // What the table answers a chat line, a seat or chips with (`failure()` bodies).
        assert_eq!(
            event(r#"{"type":"error","payload":{"success":false,"error":"chat is disabled","code":"FEATURE_DISABLED"}}"#),
            TableEvent::Gated { code: "FEATURE_DISABLED".to_string(), message: "chat is disabled".to_string() }
        );
        assert_eq!(
            event(r#"{"type":"error","payload":{"success":false,"error":"Scheduled service update","code":"MAINTENANCE"}}"#),
            TableEvent::Gated { code: "MAINTENANCE".to_string(), message: "Scheduled service update".to_string() }
        );
        for code in ["FINANCIAL_FREEZE", "PLAYER_CAPACITY", "SEAT_HELD"] {
            let frame = format!(r#"{{"type":"error","payload":{{"success":false,"error":"x","code":"{}"}}}}"#, code);
            assert_eq!(event(&frame), TableEvent::Gated { code: code.to_string(), message: "x".to_string() });
        }
        assert_eq!(
            event(r#"{"type":"seat_unavailable","payload":{"seatIndex":2,"code":"SEAT_HELD"}}"#),
            TableEvent::Gated { code: "SEAT_HELD".to_string(), message: String::new() }
        );
        // As recorded on staging: the move, on the source table's socket.
        assert_eq!(
            TableEvent::parse_frame(r#"{"type":"table_moved","payload":{"tableId":"64008eaf","seatIndex":1,"sourceTableId":"47458d6e","stateVersion":13}}"#),
            (Some(13), Some(TableEvent::TableMoved { source_table_id: "47458d6e".to_string(), table_id: "64008eaf".to_string(), seat_index: Some(1) }))
        );
    }

    #[test]
    fn a_moved_player_is_read_as_arriving_with_a_zero_based_seat() {
        // As recorded on staging (fcb515feaebb) at the destination of a move.
        let frame = r#"{"type":"table_state_update","payload":{"players":[
            {"id":"y","username":"pt_mvy","position":0,"seatIndex":0,"awaitingArrival":false,"chips":300,"status":"active","waiting":false},
            {"id":"x","username":"pt_mvx","position":1,"seatIndex":1,"awaitingArrival":true,"chips":500,"status":"disconnected","waiting":true}],"stateVersion":11}}"#;
        match event(frame) {
            TableEvent::TableState { players, .. } => {
                assert_eq!((players[0].position, players[0].awaiting_arrival), (0, false));
                assert_eq!((players[1].position, players[1].awaiting_arrival, players[1].chips), (1, true, 500));
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn pong_is_a_heartbeat_answer() {
        assert_eq!(TableEvent::parse_frame("pong"), (None, Some(TableEvent::HeartbeatAck)));
    }
    #[test]
    fn a_full_private_state_says_whose_it_is() {
        let frame = r#"{"type":"state_sync_response","payload":{"tableState":{"tableId":"t1","players":[]},"isPlayer":true,"playerData":{"id":"p1"},"currentVersion":7,"syncResult":{"type":"full"}}}"#;
        let proof = sync_proof(frame).expect("a full reply carries the proof");
        assert_eq!(proof, SyncProof { table_id: Some("t1".into()), player_id: Some("p1".into()), is_player: Some(true) });
        assert!(proof.proves("t1", "p1"));
        // Another table or another player: not ours, and the frame is dropped whole.
        for (table, player) in [("t2", "p1"), ("t1", "p2")] {
            assert!(!proof.proves(table, player) && proof.foreign(table, player));
            assert_eq!(check_sync(frame, table, player), SyncCheck::Foreign);
        }
        assert_eq!(check_sync(frame, "t1", "p1"), SyncCheck::Proof(proof.clone()));
        // A watcher's reply has no `playerData`: it is not someone else's
        // (the table is shown), but it proves no seat: no action.
        let watcher = sync_proof(r#"{"type":"state_sync_response","payload":{"tableState":{"tableId":"t1"},"isPlayer":false}}"#).unwrap();
        assert_eq!(watcher.is_player, Some(false));
        assert!(!watcher.foreign("t1", "p1") && !watcher.proves("t1", "p1"));
        // Incomplete replies prove nothing either: a missing id is not a match.
        for incomplete in [
            r#"{"type":"state_sync_response","payload":{"tableState":{"players":[]},"isPlayer":true,"playerData":{"id":"p1"}}}"#,
            r#"{"type":"state_sync_response","payload":{"tableState":{"tableId":"t1"},"isPlayer":true}}"#,
            r#"{"type":"state_sync_response","payload":{"tableState":{"tableId":"t1"},"playerData":{"id":"p1"}}}"#,
            r#"{"type":"state_sync_response","payload":{"tableState":{"tableId":"t1"},"isPlayer":false,"playerData":{"id":"p1"}}}"#,
        ] {
            let proof = sync_proof(incomplete).unwrap();
            assert!(!proof.proves("t1", "p1"), "{}", incomplete);
            assert!(!proof.foreign("t1", "p1"), "{}", incomplete);
        }
        assert_eq!(check_sync(r#"{"type":"table_state_update","payload":{}}"#, "t1", "p1"), SyncCheck::NotASync);
        // The "unchanged" reply and other frames carry none.
        assert_eq!(sync_proof(r#"{"type":"state_sync_response","payload":{"currentVersion":7,"syncResult":{"type":"unchanged"}}}"#), None);
        assert_eq!(sync_proof(r#"{"type":"chat_message","payload":{"message":"state_sync_response"}}"#), None);
    }

}
