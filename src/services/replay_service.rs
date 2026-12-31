// Private hand replay and decision equity:
// `GET /api/games/{gameId}/replay` and
// `GET /api/games/{gameId}/equity?decision={index}`.
//
// Privacy: a replay carries the signed-in player's own hole cards. Nothing
// read here is written to browser storage, put in an address or logged.
// The replay itself is handed to the caller and not kept; the equity
// answers of the open view are remembered in memory only, for that view,
// and dropped when another hand is opened, on `forget()`, on sign-out and
// on a change of account. Answers that arrive after any of those are
// refused (`ReplayError::Superseded`), never delivered.
//
// Shapes read from the backend source and recorded from staging (release
// 65419c90d3b5):
//
// * Replay `data`: `{gameId, tableId, tableName?, gameType, format,
//   completedAt, handNumber, tableNumber?, round?, dealerId, smallBlindId,
//   bigBlindId, smallBlind, bigBlind, blindPosts: [{playerId, type,
//   amount}] | null, seats: [{id, seat?, username?, openingStack?}],
//   truncated, actions: [frame], decisions: [index], hero: {playerId,
//   cards, source: "private" | "showdown" | "unavailable", netChips},
//   settlement: {communityCards, showdown: [{playerId, cards}], pot, pots:
//   [{amount, eligible, awards?: [{playerId, amount}]}], refunds, winners,
//   players: [{id, paid, award}]}}`.
// * A frame: `{index, phase, playerId, action, automatic, raised, chips,
//   own, opponents, board, potBefore, potAfter, stackBefore, stackAfter,
//   toCall, callCost, callPrice}`. The last seven are `null` when the hand
//   has no recorded blind posts or opening stack (older hands): they are
//   unknown then, not zero.
// * Equity `data`: `{gameId, decision, phase, board, callPrice, method:
//   "exact" | "monte_carlo", model: "uniform_random", trials, opponents,
//   wins, ties, losses, equity}` with `equity` a fraction from 0 to 1.
// * Refusals: 400 `INVALID_REPLAY_QUERY` / `INVALID_DECISION`, 401, 404
//   `HAND_NOT_FOUND` (in progress, older than 90 days, not this player's
//   hand, or not published yet), 422 `CARDS_UNAVAILABLE` (equity only), 429
//   with `Retry-After` (both endpoints share 30 a minute), 503.
use std::cell::RefCell;
use std::collections::HashMap;

use futures::channel::oneshot;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::services::api::{self, Auth};
use crate::services::protocol::CardDto;
use crate::types::PokerError;

/// After a first "not found" the page asks once more after this long: a
/// hand that has just finished takes a moment to be published.
pub const NOT_FOUND_RETRY_MS: u32 = 2_500;

/// What the equity figure is and is not. Shown with every equity figure.
pub const EQUITY_EXPLAINED: &str = "Equity is your share of one showdown played out from this point against random cards: every opponent still in the hand gets cards at random and the board is completed at random.";
/// What the figure leaves out. Shown with every equity figure.
pub const EQUITY_LIMITS: &str = "It does not use the cards your opponents actually held or how they tend to play, and it does not account for later betting, players folding, side pots or tournament payouts.";
/// Shown next to a call price.
pub const CALL_PRICE_EXPLAINED: &str = "The call price is the cost of calling as a share of the pot you would be contesting if betting ended there.";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A whole number of chips, or `None` when the server sent `null`, nothing
/// or something that is no number. Never a guessed zero.
fn chips<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().filter(|n| n.is_finite()).map(|n| n.round() as i64)),
        _ => None,
    })
}

fn fraction<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_f64().filter(|n| n.is_finite()))
}

fn whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_u64())
}

fn text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) if !text.is_empty() => Some(text),
        _ => None,
    })
}

/// A list that may be `null` or missing.
fn list<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(deserializer: D) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Array(items) => items.into_iter().filter_map(|item| serde_json::from_value(item).ok()).collect(),
        _ => Vec::new(),
    })
}

/// `Some(list)` when the server sent a list, `None` for `null` or nothing.
fn optional_list<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(
    deserializer: D,
) -> Result<Option<Vec<T>>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Array(items) => Some(items.into_iter().filter_map(|item| serde_json::from_value(item).ok()).collect()),
        _ => None,
    })
}

/// A player in the order the hand was dealt.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaySeat {
    #[serde(default)]
    pub id: String,
    /// The seat number at the table; older hands have none.
    #[serde(default, deserialize_with = "whole")]
    pub seat: Option<u64>,
    #[serde(default, deserialize_with = "text")]
    pub username: Option<String>,
    /// The stack before the blinds were posted; older hands have none.
    #[serde(default, deserialize_with = "chips")]
    pub opening_stack: Option<i64>,
}

/// What a blind actually posted (a short stack posts less than the blind).
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPost {
    #[serde(default)]
    pub player_id: String,
    /// `small_blind` or `big_blind`.
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default, deserialize_with = "chips")]
    pub amount: Option<i64>,
}

/// One action with the table as it stood before and after it.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayFrame {
    /// Position in the hand's full action list.
    #[serde(default)]
    pub index: usize,
    /// `pre_flop`, `flop`, `turn` or `river`.
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub player_id: String,
    #[serde(default)]
    pub action: String,
    /// Made by the server when the player's time ran out.
    #[serde(default)]
    pub automatic: bool,
    /// The action increased the wager (a bet or a raise).
    #[serde(default)]
    pub raised: bool,
    /// Chips this action added to the pot.
    #[serde(default, deserialize_with = "chips")]
    pub chips: Option<i64>,
    /// A manual decision of the signed-in player.
    #[serde(default)]
    pub own: bool,
    /// Opponents still in the hand before this action.
    #[serde(default, deserialize_with = "whole")]
    pub opponents: Option<u64>,
    /// The community cards visible at this point.
    #[serde(default, deserialize_with = "list")]
    pub board: Vec<CardDto>,
    #[serde(default, deserialize_with = "chips")]
    pub pot_before: Option<i64>,
    #[serde(default, deserialize_with = "chips")]
    pub pot_after: Option<i64>,
    #[serde(default, deserialize_with = "chips")]
    pub stack_before: Option<i64>,
    #[serde(default, deserialize_with = "chips")]
    pub stack_after: Option<i64>,
    /// The outstanding bet difference.
    #[serde(default, deserialize_with = "chips")]
    pub to_call: Option<i64>,
    /// `to_call` capped at the remaining stack.
    #[serde(default, deserialize_with = "chips")]
    pub call_cost: Option<i64>,
    /// The call cost as a fraction (0 to 1) of the chips it would contest;
    /// `None` for a free check or an unknown price.
    #[serde(default, deserialize_with = "fraction")]
    pub call_price: Option<f64>,
}

/// Where the player's own cards came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardSource {
    /// The player's private record of the deal.
    Private,
    /// The cards the player showed at showdown.
    Showdown,
    /// Not recorded; `cards` is empty and equity cannot be worked out.
    #[default]
    Unavailable,
}

impl<'de> Deserialize<'de> for CardSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Value::deserialize(deserializer)?.as_str() {
            Some("private") => CardSource::Private,
            Some("showdown") => CardSource::Showdown,
            _ => CardSource::Unavailable,
        })
    }
}

/// The signed-in player in this hand. Only these cards are private cards.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayHero {
    #[serde(default)]
    pub player_id: String,
    #[serde(default, deserialize_with = "list")]
    pub cards: Vec<CardDto>,
    #[serde(default)]
    pub source: CardSource,
    /// Award minus paid.
    #[serde(default, deserialize_with = "chips")]
    pub net_chips: Option<i64>,
}

impl ReplayHero {
    /// True when the cards are known, so equity can be asked for.
    pub fn has_cards(&self) -> bool {
        self.source != CardSource::Unavailable && !self.cards.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayAward {
    #[serde(default)]
    pub player_id: String,
    #[serde(default, deserialize_with = "chips")]
    pub amount: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPot {
    #[serde(default, deserialize_with = "chips")]
    pub amount: Option<i64>,
    #[serde(default, deserialize_with = "list")]
    pub eligible: Vec<String>,
    /// Who was paid from this pot; `None` on hands recorded without it
    /// (use `Settlement::winners` then).
    #[serde(default, deserialize_with = "optional_list")]
    pub awards: Option<Vec<ReplayAward>>,
}

/// Cards a player showed at showdown: public.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayShown {
    #[serde(default)]
    pub player_id: String,
    #[serde(default, deserialize_with = "list")]
    pub cards: Vec<CardDto>,
}

/// What a player put in and took out over the whole hand.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayResult {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "chips")]
    pub paid: Option<i64>,
    #[serde(default, deserialize_with = "chips")]
    pub award: Option<i64>,
}

impl ReplayResult {
    /// Award minus paid: the authoritative result. `None` unless both are
    /// known.
    pub fn net(&self) -> Option<i64> {
        Some(self.award? - self.paid?)
    }
}

/// How the hand ended. Shown only after the last action.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settlement {
    /// The whole board, including cards run out after an all-in.
    #[serde(default, deserialize_with = "list")]
    pub community_cards: Vec<CardDto>,
    #[serde(default, deserialize_with = "list")]
    pub showdown: Vec<ReplayShown>,
    #[serde(default, deserialize_with = "chips")]
    pub pot: Option<i64>,
    #[serde(default, deserialize_with = "list")]
    pub pots: Vec<ReplayPot>,
    /// Uncalled chips returned; apply once.
    #[serde(default, deserialize_with = "list")]
    pub refunds: Vec<ReplayAward>,
    /// Total paid to each winner over all pots.
    #[serde(default, deserialize_with = "list")]
    pub winners: Vec<ReplayAward>,
    #[serde(default, deserialize_with = "list")]
    pub players: Vec<ReplayResult>,
}

impl Settlement {
    pub fn result_of(&self, player_id: &str) -> Option<&ReplayResult> {
        self.players.iter().find(|player| player.id == player_id)
    }

    pub fn shown_by(&self, player_id: &str) -> Option<&[CardDto]> {
        self.showdown.iter().find(|shown| shown.player_id == player_id).map(|shown| shown.cards.as_slice())
    }
}

/// A completed hand the signed-in player was dealt into.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Replay {
    #[serde(default)]
    pub game_id: String,
    #[serde(default, deserialize_with = "text")]
    pub table_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub table_name: Option<String>,
    /// `texas_holdem` or `omaha`.
    #[serde(default)]
    pub game_type: String,
    /// `cash` or `tournament`.
    #[serde(default)]
    pub format: String,
    /// Unix milliseconds.
    #[serde(default, deserialize_with = "fraction")]
    pub completed_at: Option<f64>,
    #[serde(default, deserialize_with = "whole")]
    pub hand_number: Option<u64>,
    /// Tournament table number.
    #[serde(default, deserialize_with = "whole")]
    pub table_number: Option<u64>,
    /// Tournament round.
    #[serde(default, deserialize_with = "whole")]
    pub round: Option<u64>,
    #[serde(default, deserialize_with = "text")]
    pub dealer_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub small_blind_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub big_blind_id: Option<String>,
    /// The scheduled blinds. What was actually posted is in `blind_posts`.
    #[serde(default, deserialize_with = "chips")]
    pub small_blind: Option<i64>,
    #[serde(default, deserialize_with = "chips")]
    pub big_blind: Option<i64>,
    /// `None` on older hands: the posts are unknown then, and so are the
    /// stacks, pots and call figures of every frame.
    #[serde(default, deserialize_with = "optional_list")]
    pub blind_posts: Option<Vec<ReplayPost>>,
    #[serde(default, deserialize_with = "list")]
    pub seats: Vec<ReplaySeat>,
    /// The action list was cut at the server's limit: actions are missing
    /// between the last frame and the settlement.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, deserialize_with = "list")]
    pub actions: Vec<ReplayFrame>,
    /// Indexes into `actions` of the player's own manual decisions.
    #[serde(default, deserialize_with = "list")]
    pub decisions: Vec<usize>,
    #[serde(default)]
    pub hero: ReplayHero,
    #[serde(default)]
    pub settlement: Settlement,
}

impl Replay {
    pub fn is_tournament(&self) -> bool {
        self.format == "tournament"
    }

    pub fn is_omaha(&self) -> bool {
        self.game_type == "omaha"
    }

    pub fn seat_of(&self, player_id: &str) -> Option<&ReplaySeat> {
        self.seats.iter().find(|seat| seat.id == player_id)
    }

    /// The name recorded for a player, if any.
    pub fn name_of(&self, player_id: &str) -> Option<&str> {
        self.seat_of(player_id).and_then(|seat| seat.username.as_deref())
    }

    /// What this player actually posted as blinds; `None` when the posts
    /// were not recorded (unknown, not zero), `Some(0)` for a player who
    /// posted nothing in a hand whose posts are known.
    pub fn posted_by(&self, player_id: &str) -> Option<i64> {
        let posts = self.blind_posts.as_ref()?;
        posts.iter().filter(|post| post.player_id == player_id).try_fold(0i64, |sum, post| Some(sum + post.amount?))
    }

    /// The stack a player starts the action with: opening stack minus the
    /// blinds actually posted. `None` when either is unknown.
    pub fn starting_stack(&self, player_id: &str) -> Option<i64> {
        Some(self.seat_of(player_id)?.opening_stack? - self.posted_by(player_id)?)
    }

    /// The pot before the first action: the blinds actually posted.
    pub fn starting_pot(&self) -> Option<i64> {
        self.blind_posts.as_ref()?.iter().try_fold(0i64, |sum, post| Some(sum + post.amount?))
    }

    /// True when `index` is one of the player's own manual decisions, the
    /// only actions equity can be asked for.
    pub fn is_decision(&self, index: usize) -> bool {
        self.decisions.contains(&index)
    }

    /// Whether equity can be asked for at all in this hand.
    pub fn equity_available(&self) -> bool {
        self.hero.has_cards() && !self.decisions.is_empty()
    }
}

/// How an equity figure was worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// Every opposing hand was counted (heads-up Hold'em on the river).
    Exact,
    /// Sampled: an estimate.
    MonteCarlo,
    /// A method this client does not know; treated as an estimate.
    Other(String),
}

impl<'de> Deserialize<'de> for Method {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Value::deserialize(deserializer)?.as_str() {
            Some("exact") => Method::Exact,
            Some("monte_carlo") => Method::MonteCarlo,
            Some(other) => Method::Other(other.to_string()),
            None => Method::Other(String::new()),
        })
    }
}

/// The equity of one of the player's decisions.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Equity {
    #[serde(default)]
    pub game_id: String,
    pub decision: usize,
    #[serde(default)]
    pub phase: String,
    /// The community cards visible at the decision.
    #[serde(default, deserialize_with = "list")]
    pub board: Vec<CardDto>,
    #[serde(default, deserialize_with = "fraction")]
    pub call_price: Option<f64>,
    pub method: Method,
    #[serde(default, deserialize_with = "whole")]
    pub trials: Option<u64>,
    #[serde(default, deserialize_with = "whole")]
    pub opponents: Option<u64>,
    #[serde(default, deserialize_with = "whole")]
    pub wins: Option<u64>,
    #[serde(default, deserialize_with = "whole")]
    pub ties: Option<u64>,
    #[serde(default, deserialize_with = "whole")]
    pub losses: Option<u64>,
    /// A fraction from 0 to 1.
    pub equity: f64,
}

impl Equity {
    pub fn is_exact(&self) -> bool {
        self.method == Method::Exact
    }

    /// "61.5%": one decimal at most, for exact and estimated figures alike.
    pub fn percent_text(&self) -> String {
        share_text(self.equity)
    }

    /// "Exact" or "Estimate", with how it was reached.
    pub fn method_text(&self) -> String {
        let counted = |noun: &str| self.trials.map(|trials| format!("{} {}", grouped(trials), noun));
        match (&self.method, self.trials) {
            (Method::Exact, _) => match counted("opposing hands") {
                Some(counted) => format!("Exact: all {} counted", counted),
                None => "Exact".to_string(),
            },
            (_, Some(_)) => format!("Estimate from {}", counted("random deals").unwrap_or_default()),
            _ => "Estimate".to_string(),
        }
    }

    /// "~61.5%" for an estimate, "61.5%" for an exact figure.
    pub fn headline(&self) -> String {
        if self.is_exact() {
            self.percent_text()
        } else {
            format!("about {}", self.percent_text())
        }
    }
}

fn grouped(count: u64) -> String {
    crate::utils::format::chips(count.min(i64::MAX as u64) as i64)
}

/// A fraction from 0 to 1 as a percentage with at most one decimal:
/// `0.6153` is "61.5%", `0.25` is "25%", `1.0` is "100%".
pub fn share_text(fraction: f64) -> String {
    if !fraction.is_finite() {
        return "–".to_string();
    }
    let tenths = (fraction.clamp(0.0, 1.0) * 1000.0).round() as u64;
    if tenths % 10 == 0 {
        format!("{}%", tenths / 10)
    } else {
        format!("{}.{}%", tenths / 10, tenths % 10)
    }
}

/// A call price for display: "48.9%", or a dash when there is none (a
/// free check, or figures the hand does not record).
pub fn price_text(call_price: Option<f64>) -> String {
    call_price.map_or_else(|| "–".to_string(), share_text)
}

/// Chips for display, with a dash for an unknown amount.
pub fn chips_text(amount: Option<i64>) -> String {
    amount.map_or_else(|| "–".to_string(), crate::utils::format::chips)
}

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// Why a replay or an equity figure is not there.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplayError {
    /// 404: the hand is still in progress, older than 90 days, not a hand
    /// this player was dealt into, or not published yet.
    NotAvailable,
    /// 401, or nobody is signed in.
    SignedOut,
    /// 429: wait this many seconds.
    Limited(u32),
    /// 503 or the server could not be reached.
    Unavailable,
    /// 422 `CARDS_UNAVAILABLE`: the player's cards were not recorded, so
    /// there is no equity. Playback still works.
    CardsUnavailable,
    /// 400: not a game id, or not one of the player's decisions.
    Invalid(String),
    /// The view moved on (another hand or decision, sign-out, another
    /// account) before the answer came. Show nothing for it.
    Superseded,
    Other(String),
}

impl ReplayError {
    /// A plain sentence for the page.
    pub fn text(&self) -> String {
        match self {
            ReplayError::NotAvailable => "This hand is not available: it may still be in progress, be older than 90 days, or not be a hand you were dealt into.".to_string(),
            ReplayError::SignedOut => "You are signed out. Sign in again to replay your hands.".to_string(),
            ReplayError::Limited(seconds) => format!("Too many requests in a short time. Try again in {} s.", seconds),
            ReplayError::Unavailable => "Hand replay is temporarily unavailable. Try again in a moment.".to_string(),
            ReplayError::CardsUnavailable => "Your cards were not recorded for this hand, so its equity cannot be worked out. The replay still works.".to_string(),
            ReplayError::Invalid(message) | ReplayError::Other(message) => message.clone(),
            ReplayError::Superseded => String::new(),
        }
    }
}

/// Sort a refusal by status, then code.
pub fn failure_from(status: Option<u16>, code: Option<&str>, retry_after: Option<u64>, message: &str) -> ReplayError {
    match (status, code) {
        (Some(404), _) | (_, Some("HAND_NOT_FOUND")) => ReplayError::NotAvailable,
        (Some(422), _) | (_, Some("CARDS_UNAVAILABLE")) => ReplayError::CardsUnavailable,
        (Some(401), _) => ReplayError::SignedOut,
        (Some(429), _) => ReplayError::Limited(retry_after.unwrap_or(60).clamp(1, 600) as u32),
        (Some(503), _) => ReplayError::Unavailable,
        (Some(400), _) | (_, Some("INVALID_REPLAY_QUERY" | "INVALID_DECISION")) => ReplayError::Invalid(message.to_string()),
        _ => ReplayError::Other(message.to_string()),
    }
}

fn failure_of(error: &PokerError) -> ReplayError {
    let message = match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    };
    if matches!(error, PokerError::NetworkError(_)) {
        return ReplayError::Unavailable;
    }
    let status = api::error_status(error).or(matches!(error, PokerError::AuthenticationError(_)).then_some(401));
    failure_from(status, api::error_code(error).as_deref(), api::retry_after_seconds(error), &message)
}

/// How long to wait before asking again after a "not found", given how
/// many times this view has been told so: once, after
/// `NOT_FOUND_RETRY_MS`; after that the answer stands.
pub fn not_found_retry_ms(times_not_found: u32) -> Option<u32> {
    (times_not_found == 1).then_some(NOT_FOUND_RETRY_MS)
}

/// The waits before asking again for a hand this browser saw finish a
/// moment ago (Phase 8E.1: history publication can take a moment, and
/// `HAND_NOT_FOUND` is then not the last word). Bounded: three more
/// lookups at most, each of which counts toward the 30 a minute.
pub const JUST_FINISHED_RETRY_MS: [u32; 3] = [1_500, 3_000, 6_000];
/// How long after it finished a hand counts as "just finished".
pub const JUST_FINISHED_WINDOW_MS: f64 = 120_000.0;

/// `not_found_retry_ms`, with the backoff for a hand that this browser
/// saw at the table within the last two minutes.
pub fn not_found_retry_after(times_not_found: u32, just_finished: bool) -> Option<u32> {
    if just_finished {
        (times_not_found >= 1).then(|| JUST_FINISHED_RETRY_MS.get(times_not_found as usize - 1).copied()).flatten()
    } else {
        not_found_retry_ms(times_not_found)
    }
}

/// True for the lower-case hexadecimal UUIDs the server uses as game ids.
/// Anything else is never sent.
pub fn is_game_id(text: &str) -> bool {
    text.len() == 36
        && text.chars().enumerate().all(|(index, c)| match index {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn replay_path(game_id: &str) -> String {
    format!("/api/games/{}/replay", game_id)
}

fn equity_path(game_id: &str, decision: usize) -> String {
    format!("/api/games/{}/equity?decision={}", game_id, decision)
}

// ---------------------------------------------------------------------------
// The open view
// ---------------------------------------------------------------------------

/// The one hand being looked at. Everything in it is private to `owner`.
#[derive(Default)]
struct View {
    /// Bumped whenever the view changes hands or is closed; an answer that
    /// was asked for under an older number is refused.
    generation: u64,
    owner: Option<String>,
    game_id: Option<String>,
    /// The decision the player selected last; only its answer is handed out.
    selected: Option<usize>,
    /// Equity already worked out in this view.
    known: HashMap<usize, Equity>,
    /// Decisions being asked for, with who waits for each.
    waiting: HashMap<usize, Vec<oneshot::Sender<Result<Equity, ReplayError>>>>,
}

impl View {
    /// Close the view: drop what is known and refuse what is on its way.
    fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.game_id = None;
        self.selected = None;
        self.known.clear();
        for (_, waiters) in self.waiting.drain() {
            for waiter in waiters {
                let _ = waiter.send(Err(ReplayError::Superseded));
            }
        }
    }

    /// Start looking at `game_id` as `owner`; returns the generation the
    /// read belongs to.
    fn open(&mut self, owner: &str, game_id: &str) -> u64 {
        self.close();
        self.owner = Some(owner.to_string());
        self.game_id = Some(game_id.to_string());
        self.generation
    }

    fn is_current(&self, generation: u64, owner: Option<&str>) -> bool {
        self.generation == generation && self.owner.as_deref() == owner && owner.is_some()
    }

    /// What to do about a request for the equity of `decision`.
    fn select(&mut self, owner: &str, game_id: &str, decision: usize) -> Selection {
        if self.owner.as_deref() != Some(owner) || self.game_id.as_deref() != Some(game_id) {
            // A hand the view was not opened for (the page reads the
            // replay first): treat it as a fresh view of that hand.
            self.open(owner, game_id);
        }
        self.selected = Some(decision);
        if let Some(known) = self.known.get(&decision) {
            return Selection::Known(Box::new(known.clone()));
        }
        let (sender, receiver) = oneshot::channel();
        let asking = self.waiting.contains_key(&decision);
        self.waiting.entry(decision).or_default().push(sender);
        if asking {
            Selection::Wait(receiver)
        } else {
            Selection::Ask(receiver, self.generation)
        }
    }

    /// Take in the answer for `decision` asked under `generation`.
    /// Remembers a figure of the current view and tells those who wait:
    /// the figure when the decision is still the selected one, otherwise
    /// `Superseded`.
    fn settle(&mut self, generation: u64, owner: Option<&str>, decision: usize, answer: Result<Equity, ReplayError>) {
        if !self.is_current(generation, owner) {
            // The view was closed meanwhile; `close` already told everyone.
            return;
        }
        if let Ok(figure) = &answer {
            self.known.insert(decision, figure.clone());
        }
        let selected = self.selected == Some(decision);
        for waiter in self.waiting.remove(&decision).unwrap_or_default() {
            let _ = waiter.send(if selected { answer.clone() } else { Err(ReplayError::Superseded) });
        }
    }
}

enum Selection {
    Known(Box<Equity>),
    /// Somebody already asked; wait for the same answer.
    Wait(oneshot::Receiver<Result<Equity, ReplayError>>),
    /// Send the request, under this generation.
    Ask(oneshot::Receiver<Result<Equity, ReplayError>>, u64),
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn view<T>(work: impl FnOnce(&mut View) -> T) -> T {
    VIEW.with(|view| work(&mut view.borrow_mut()))
}

fn account() -> Option<String> {
    use crate::services::auth_service;
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

/// Close the view when the session ends or changes hands, wherever the
/// page is. Installed once, on first use.
fn watch_session() {
    if WATCHING.with(|watching| watching.replace(true)) {
        return;
    }
    if let Some(window) = web_sys::window() {
        gloo_events::EventListener::new(&window, api::SESSION_EVENT, |_| {
            let now = account();
            view(|view| {
                if view.owner != now {
                    view.close();
                    view.owner = None;
                }
            });
        })
        .forget();
    }
}

/// Drop everything about the open hand and refuse the answers on their
/// way. Call when the replay page closes.
pub fn forget() {
    view(View::close);
}

/// Read the replay of a hand and make it the open view (the equity
/// remembered for any other hand is dropped). The replay is returned and
/// not kept here.
pub async fn replay(game_id: &str) -> Result<Replay, ReplayError> {
    watch_session();
    let Some(owner) = account() else {
        forget();
        return Err(ReplayError::SignedOut);
    };
    if !is_game_id(game_id) {
        forget();
        return Err(ReplayError::NotAvailable);
    }
    let generation = view(|view| view.open(&owner, game_id));
    let answer = api::get::<Value>(&replay_path(game_id), Auth::Bearer).await;
    let answer = match answer {
        Ok(data) => serde_json::from_value::<Replay>(data)
            .map_err(|_| ReplayError::Other("The server sent a replay this app could not read.".to_string())),
        Err(error) => Err(failure_of(&error)),
    };
    if !view(|view| view.is_current(generation, account().as_deref())) {
        return Err(ReplayError::Superseded);
    }
    answer
}

/// The equity of one of the player's own decisions in the open hand.
///
/// One request per decision for the life of the view: a figure already
/// worked out is returned at once, and a decision being asked for is not
/// asked for twice. Only the decision selected last gets its answer; an
/// earlier selection resolves to `ReplayError::Superseded` (its figure is
/// still remembered, so selecting it again costs nothing).
pub async fn equity(game_id: &str, decision: usize) -> Result<Equity, ReplayError> {
    watch_session();
    let Some(owner) = account() else {
        forget();
        return Err(ReplayError::SignedOut);
    };
    if !is_game_id(game_id) {
        return Err(ReplayError::NotAvailable);
    }
    let (receiver, generation) = match view(|view| view.select(&owner, game_id, decision)) {
        Selection::Known(figure) => return Ok(*figure),
        Selection::Wait(receiver) => (receiver, None),
        Selection::Ask(receiver, generation) => (receiver, Some(generation)),
    };
    if let Some(generation) = generation {
        let answer = match api::get::<Value>(&equity_path(game_id, decision), Auth::Bearer).await {
            Ok(data) => serde_json::from_value::<Equity>(data)
                .map_err(|_| ReplayError::Other("The server sent a figure this app could not read.".to_string())),
            Err(error) => Err(failure_of(&error)),
        };
        // An answer for another decision than the one asked about is no answer.
        let answer = answer.and_then(|figure| {
            if figure.decision == decision {
                Ok(figure)
            } else {
                Err(ReplayError::Other("The server answered for a different decision.".to_string()))
            }
        });
        view(|view| view.settle(generation, account().as_deref(), decision, answer));
    }
    receiver.await.unwrap_or(Err(ReplayError::Superseded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "33de8837-74b8-4134-93da-8e3fa0af7b8c";
    const B: &str = "79615574-85fe-4c4b-ac5b-324219bcac29";
    const GAME: &str = "fe64a62a-486b-488b-acf0-cc66acced9dd";
    const OTHER_GAME: &str = "1083e56d-9bca-413f-ac21-b4ce5edbe62e";

    fn full() -> Value {
        // As recorded from staging: heads-up cash hand, no showdown.
        json!({"gameId": GAME, "tableId": "5fd430c4-9e07-470d-bd62-8eacdd816c8e", "tableName": "pt rp 8pisw",
            "gameType": "texas_holdem", "format": "cash", "completedAt": 1798585509497u64, "handNumber": 3,
            "dealerId": A, "smallBlindId": A, "bigBlindId": B, "bigBlind": 10, "smallBlind": 5,
            "blindPosts": [{"playerId": A, "type": "small_blind", "amount": 5}, {"playerId": B, "type": "big_blind", "amount": 10}],
            "seats": [{"id": A, "seat": 0, "username": "pt_rp8piswa", "openingStack": 1015}, {"id": B, "seat": 1, "username": "pt_rp8piswb", "openingStack": 985}],
            "truncated": false,
            "actions": [
                {"index": 0, "phase": "pre_flop", "playerId": A, "action": "call", "automatic": false, "raised": false, "chips": 5, "own": true, "opponents": 1, "board": [], "potBefore": 15, "potAfter": 20, "stackBefore": 1010, "stackAfter": 1005, "toCall": 5, "callCost": 5, "callPrice": 0.25},
                {"index": 1, "phase": "pre_flop", "playerId": B, "action": "check", "automatic": false, "raised": false, "chips": 0, "own": false, "opponents": 1, "board": [], "potBefore": 20, "potAfter": 20, "stackBefore": 975, "stackAfter": 975, "toCall": 0, "callCost": 0, "callPrice": null},
                {"index": 2, "phase": "flop", "playerId": A, "action": "raise", "automatic": false, "raised": true, "chips": 20, "own": true, "opponents": 1,
                 "board": [{"suit": "diamonds", "rank": "Q"}, {"suit": "hearts", "rank": "6"}, {"suit": "hearts", "rank": "J"}],
                 "potBefore": 20, "potAfter": 40, "stackBefore": 1005, "stackAfter": 985, "toCall": 0, "callCost": 0, "callPrice": null}
            ],
            "decisions": [0, 2],
            "hero": {"playerId": A, "cards": [{"suit": "hearts", "rank": "K"}, {"suit": "diamonds", "rank": "10"}], "source": "private", "netChips": 10},
            "settlement": {"communityCards": [{"suit": "diamonds", "rank": "Q"}, {"suit": "hearts", "rank": "6"}, {"suit": "hearts", "rank": "J"}],
                "showdown": [], "pot": 40,
                "pots": [{"amount": 40, "eligible": [A], "awards": [{"playerId": A, "amount": 40}]}],
                "refunds": [], "winners": [{"playerId": A, "amount": 40}],
                "players": [{"id": A, "paid": 30, "award": 40}, {"id": B, "paid": 10, "award": 0}]}})
    }

    #[test]
    fn a_full_hand_as_recorded_from_staging() {
        let hand: Replay = serde_json::from_value(full()).unwrap();
        assert_eq!(hand.game_id, GAME);
        assert_eq!(hand.table_name.as_deref(), Some("pt rp 8pisw"));
        assert_eq!((hand.small_blind, hand.big_blind), (Some(5), Some(10)));
        assert_eq!(hand.completed_at, Some(1798585509497.0));
        assert_eq!(hand.seats.len(), 2);
        assert_eq!(hand.seats[0].seat, Some(0), "seat number zero is a seat, not a missing value");
        assert_eq!(hand.name_of(B), Some("pt_rp8piswb"));
        // Opening stack minus what was actually posted.
        assert_eq!(hand.starting_stack(A), Some(1010));
        assert_eq!(hand.starting_stack(B), Some(975));
        assert_eq!(hand.starting_pot(), Some(15));
        assert_eq!(hand.actions.len(), 3);
        let first = &hand.actions[0];
        assert!(first.own && !first.automatic && !first.raised);
        assert_eq!((first.pot_before, first.pot_after, first.stack_before, first.stack_after), (Some(15), Some(20), Some(1010), Some(1005)));
        assert_eq!((first.to_call, first.call_cost, first.call_price), (Some(5), Some(5), Some(0.25)));
        // A free check: zero to call is a real zero, and there is no price.
        let check = &hand.actions[1];
        assert_eq!((check.to_call, check.call_cost, check.call_price, check.chips), (Some(0), Some(0), None, Some(0)));
        assert_eq!(hand.actions[2].board.len(), 3);
        assert_eq!(hand.decisions, [0, 2]);
        assert!(hand.is_decision(2) && !hand.is_decision(1));
        assert_eq!(hand.hero.source, CardSource::Private);
        assert_eq!(hand.hero.cards.len(), 2);
        assert!(hand.hero.has_cards() && hand.equity_available());
        assert_eq!(hand.hero.net_chips, Some(10));
        assert_eq!(hand.settlement.result_of(A).and_then(ReplayResult::net), Some(10));
        assert_eq!(hand.settlement.result_of(B).and_then(ReplayResult::net), Some(-10));
        assert_eq!(hand.settlement.pots[0].awards.as_ref().map(Vec::len), Some(1));
        assert!(hand.settlement.shown_by(B).is_none(), "no cards of an opponent without a showdown");
        assert!(!hand.truncated && !hand.is_tournament() && !hand.is_omaha());
    }

    #[test]
    fn an_older_hand_keeps_what_is_missing_missing() {
        // No blind posts, no seats numbers, no opening stacks, no private
        // cards: the server sends null for everything it cannot derive.
        let hand: Replay = serde_json::from_value(json!({
            "gameId": GAME, "tableId": "t", "gameType": "texas_holdem", "format": "cash", "completedAt": 1790000000000u64,
            "handNumber": 12, "dealerId": A, "smallBlindId": A, "bigBlindId": B, "bigBlind": 10, "smallBlind": 5,
            "blindPosts": null,
            "seats": [{"id": A}, {"id": B, "username": "old_timer"}],
            "truncated": false,
            "actions": [{"index": 0, "phase": "pre_flop", "playerId": A, "action": "call", "automatic": false, "raised": false, "chips": 5,
                "own": true, "opponents": 1, "board": [], "potBefore": null, "potAfter": null, "stackBefore": null, "stackAfter": null,
                "toCall": null, "callCost": null, "callPrice": null}],
            "decisions": [0],
            "hero": {"playerId": A, "cards": [], "source": "unavailable", "netChips": -5},
            "settlement": {"communityCards": [], "showdown": [], "pot": 15, "pots": [{"amount": 15, "eligible": [B]}], "winners": [{"playerId": B, "amount": 15}],
                "players": [{"id": A, "paid": 5, "award": 0}, {"id": B, "paid": 10, "award": 15}]}
        }))
        .unwrap();
        assert_eq!(hand.blind_posts, None);
        assert_eq!(hand.posted_by(A), None, "unknown, not zero");
        assert_eq!(hand.starting_pot(), None);
        assert_eq!(hand.seats[0].seat, None);
        assert_eq!(hand.seats[0].opening_stack, None);
        assert_eq!(hand.seats[0].username, None);
        assert_eq!(hand.starting_stack(A), None);
        let frame = &hand.actions[0];
        assert_eq!((frame.pot_before, frame.stack_before, frame.to_call, frame.call_cost, frame.call_price), (None, None, None, None, None));
        assert_eq!(frame.chips, Some(5), "what the action added is recorded");
        assert_eq!(hand.hero.source, CardSource::Unavailable);
        assert!(!hand.hero.has_cards() && !hand.equity_available());
        assert_eq!(hand.settlement.pots[0].awards, None, "no per-pot awards: use the winners");
        assert!(hand.settlement.refunds.is_empty());
        assert_eq!(chips_text(frame.stack_before), "–");
        assert_eq!(chips_text(Some(0)), "0");
        assert_eq!(price_text(None), "–");
    }

    #[test]
    fn known_posts_make_a_missing_post_a_real_zero_and_a_short_blind_counts_as_posted() {
        let mut value = full();
        // The big blind was short: 7 posted of a scheduled 10.
        value["blindPosts"][1]["amount"] = json!(7);
        value["seats"][1]["openingStack"] = json!(7);
        value["seats"].as_array_mut().unwrap().push(json!({"id": "third", "seat": 4, "openingStack": 500}));
        let hand: Replay = serde_json::from_value(value).unwrap();
        assert_eq!(hand.posted_by(B), Some(7));
        assert_eq!(hand.starting_stack(B), Some(0), "all in on the blind");
        assert_eq!(hand.big_blind, Some(10), "the scheduled blind is still 10");
        assert_eq!(hand.starting_pot(), Some(12));
        assert_eq!(hand.posted_by("third"), Some(0));
        assert_eq!(hand.starting_stack("third"), Some(500));
    }

    #[test]
    fn a_truncated_hand_and_a_tournament() {
        let mut value = full();
        value["truncated"] = json!(true);
        value["format"] = json!("tournament");
        value["gameType"] = json!("omaha");
        value["tableNumber"] = json!(3);
        value["round"] = json!(2);
        let hand: Replay = serde_json::from_value(value).unwrap();
        assert!(hand.truncated && hand.is_tournament() && hand.is_omaha());
        assert_eq!((hand.table_number, hand.round), (Some(3), Some(2)));
        // The settlement is complete even though actions are missing.
        assert_eq!(hand.settlement.result_of(A).and_then(ReplayResult::net), Some(10));
    }

    #[test]
    fn cards_from_the_showdown_and_opponents_only_from_the_showdown() {
        let mut value = full();
        value["hero"]["source"] = json!("showdown");
        value["settlement"]["showdown"] = json!([
            {"playerId": A, "cards": [{"suit": "hearts", "rank": "K"}, {"suit": "diamonds", "rank": "10"}]},
            {"playerId": B, "cards": [{"suit": "clubs", "rank": "2"}, {"suit": "spades", "rank": "7"}]}
        ]);
        let hand: Replay = serde_json::from_value(value).unwrap();
        assert_eq!(hand.hero.source, CardSource::Showdown);
        assert!(hand.hero.has_cards() && hand.equity_available());
        assert_eq!(hand.settlement.shown_by(B).map(<[CardDto]>::len), Some(2));
        // An unknown source is treated as no cards, even if some arrive.
        let mut value = full();
        value["hero"]["source"] = json!("leaked");
        let hand: Replay = serde_json::from_value(value).unwrap();
        assert_eq!(hand.hero.source, CardSource::Unavailable);
        assert!(!hand.hero.has_cards());
    }

    #[test]
    fn a_newer_or_sparser_server_still_parses() {
        let hand: Replay = serde_json::from_value(json!({"gameId": GAME, "somethingNew": [1, 2], "seats": null, "actions": null})).unwrap();
        assert!(hand.seats.is_empty() && hand.actions.is_empty() && hand.decisions.is_empty());
        assert_eq!(hand.hero.source, CardSource::Unavailable);
        assert_eq!((hand.big_blind, hand.completed_at, hand.hand_number), (None, None, None));
    }

    fn figure(decision: usize, method: &str, equity: f64, trials: u64) -> Equity {
        serde_json::from_value(json!({"gameId": GAME, "decision": decision, "phase": "flop", "board": [], "callPrice": 90.0 / 184.0,
            "method": method, "model": "uniform_random", "trials": trials, "opponents": 1, "wins": 2467, "ties": 107, "losses": 1522, "equity": equity}))
        .unwrap()
    }

    #[test]
    fn equity_reads_and_is_worded_honestly() {
        let estimate = figure(3, "monte_carlo", 0.6153564453125, 4096);
        assert_eq!(estimate.method, Method::MonteCarlo);
        assert_eq!(estimate.percent_text(), "61.5%", "one decimal at most");
        assert_eq!(estimate.headline(), "about 61.5%");
        assert_eq!(estimate.method_text(), "Estimate from 4,096 random deals");
        assert_eq!((estimate.wins, estimate.ties, estimate.losses, estimate.opponents), (Some(2467), Some(107), Some(1522), Some(1)));
        assert_eq!(price_text(estimate.call_price), "48.9%", "90 / 184");
        let exact = figure(7, "exact", 0.25, 990);
        assert!(exact.is_exact());
        assert_eq!(exact.headline(), "25%");
        assert_eq!(exact.method_text(), "Exact: all 990 opposing hands counted");
        // A method this client does not know is never called exact.
        let unknown = figure(1, "quantum", 0.5, 10);
        assert!(!unknown.is_exact());
        assert!(unknown.headline().starts_with("about"));
        assert_eq!(share_text(1.0), "100%");
        assert_eq!(share_text(0.0), "0%");
        assert_eq!(share_text(0.33333), "33.3%");
        assert_eq!(share_text(0.9996), "100%");
        assert_eq!(share_text(f64::NAN), "–");
        // The fixed texts give no advice.
        for text in [EQUITY_EXPLAINED, EQUITY_LIMITS, CALL_PRICE_EXPLAINED] {
            let lower = text.to_lowercase();
            for word in ["should", "good", "bad", "correct", "mistake", "profitable", "+ev"] {
                assert!(!lower.contains(word), "{}: {}", word, text);
            }
        }
        for missing in ["opponents actually held", "later betting", "folding", "side pots", "tournament payouts"] {
            assert!(EQUITY_LIMITS.contains(missing), "{}", missing);
        }
    }

    #[test]
    fn refusals_are_sorted_by_status_and_code() {
        assert_eq!(failure_from(Some(404), Some("HAND_NOT_FOUND"), None, "Hand not found"), ReplayError::NotAvailable);
        assert_eq!(failure_from(Some(422), Some("CARDS_UNAVAILABLE"), None, "x"), ReplayError::CardsUnavailable);
        assert_eq!(failure_from(Some(401), Some("401"), None, "x"), ReplayError::SignedOut);
        assert_eq!(failure_from(Some(429), Some("RATE_LIMIT_EXCEEDED"), Some(55), "x"), ReplayError::Limited(55));
        assert_eq!(failure_from(Some(429), None, None, "x"), ReplayError::Limited(60));
        assert_eq!(failure_from(Some(503), None, None, "Hand analysis unavailable"), ReplayError::Unavailable);
        assert_eq!(
            failure_from(Some(400), Some("INVALID_DECISION"), None, "Select one of your decisions"),
            ReplayError::Invalid("Select one of your decisions".to_string())
        );
        assert_eq!(failure_from(None, None, None, "odd"), ReplayError::Other("odd".to_string()));
        // "Not available" names the three causes and nothing about the hand.
        let text = ReplayError::NotAvailable.text();
        assert!(text.contains("in progress") && text.contains("90 days") && text.contains("dealt into"));
        assert!(ReplayError::Superseded.text().is_empty());
    }

    #[test]
    fn not_found_is_retried_once() {
        assert_eq!(not_found_retry_ms(1), Some(NOT_FOUND_RETRY_MS));
        assert_eq!(not_found_retry_ms(2), None, "the second answer stands");
        assert_eq!(not_found_retry_ms(3), None);
        assert_eq!(not_found_retry_ms(0), None, "nothing to retry before a first answer");
    }

    #[test]
    fn a_hand_that_just_finished_is_asked_for_with_backoff_and_a_bound() {
        assert_eq!(not_found_retry_after(0, true), None);
        assert_eq!(not_found_retry_after(1, true), Some(1_500));
        assert_eq!(not_found_retry_after(2, true), Some(3_000));
        assert_eq!(not_found_retry_after(3, true), Some(6_000));
        assert_eq!(not_found_retry_after(4, true), None, "after three more lookups the answer stands");
        // Any other hand: once, as before.
        assert_eq!(not_found_retry_after(1, false), Some(NOT_FOUND_RETRY_MS));
        assert_eq!(not_found_retry_after(2, false), None);
    }

    #[test]
    fn only_game_ids_are_sent() {
        assert!(is_game_id(GAME));
        for bad in ["", "abc", "fe64a62a-486b-488b-acf0-cc66acced9d", "fe64a62a-486b-488b-acf0-cc66acced9dd/", "fe64a62a_486b_488b_acf0_cc66acced9dd", "../../players/me/hands?limit=1&x=aaaaaaa", "ge64a62a-486b-488b-acf0-cc66acced9dd"] {
            assert!(!is_game_id(bad), "{}", bad);
        }
        assert_eq!(replay_path(GAME), format!("/api/games/{}/replay", GAME), "no query on the replay");
        assert_eq!(equity_path(GAME, 3), format!("/api/games/{}/equity?decision=3", GAME));
    }

    fn outcome(receiver: &mut oneshot::Receiver<Result<Equity, ReplayError>>) -> Option<Result<Equity, ReplayError>> {
        receiver.try_recv().ok().flatten()
    }

    #[test]
    fn one_request_per_decision_and_only_the_selected_answer_is_delivered() {
        let mut view = View::default();
        let generation = view.open("me", GAME);
        // Select decision 0, then decision 3 before 0 has answered.
        let Selection::Ask(mut first, asked_under) = view.select("me", GAME, 0) else { panic!("the first selection asks") };
        assert_eq!(asked_under, generation);
        let Selection::Ask(mut second, _) = view.select("me", GAME, 3) else { panic!("another decision asks") };
        // Selecting 3 again while it is on its way does not ask again.
        let Selection::Wait(mut again) = view.select("me", GAME, 3) else { panic!("no second request for the same decision") };
        // The late answer for 0 is remembered but not delivered.
        view.settle(generation, Some("me"), 0, Ok(figure(0, "monte_carlo", 0.58, 4096)));
        assert_eq!(outcome(&mut first), Some(Err(ReplayError::Superseded)));
        view.settle(generation, Some("me"), 3, Ok(figure(3, "monte_carlo", 0.61, 4096)));
        assert_eq!(outcome(&mut second).map(|answer| answer.map(|figure| figure.decision)), Some(Ok(3)));
        assert_eq!(outcome(&mut again).map(|answer| answer.map(|figure| figure.decision)), Some(Ok(3)));
        // Both are now known: selecting either costs no request.
        assert!(matches!(view.select("me", GAME, 0), Selection::Known(figure) if figure.decision == 0));
        assert!(matches!(view.select("me", GAME, 3), Selection::Known(_)));
        assert!(view.waiting.is_empty());
    }

    #[test]
    fn a_failed_figure_is_not_remembered() {
        let mut view = View::default();
        let generation = view.open("me", GAME);
        let Selection::Ask(mut waiting, _) = view.select("me", GAME, 2) else { panic!() };
        view.settle(generation, Some("me"), 2, Err(ReplayError::Limited(30)));
        assert_eq!(outcome(&mut waiting), Some(Err(ReplayError::Limited(30))));
        assert!(matches!(view.select("me", GAME, 2), Selection::Ask(..)), "it can be asked for again");
    }

    #[test]
    fn answers_for_another_hand_a_closed_view_or_another_account_are_refused() {
        // Another hand is opened while a figure is on its way.
        let mut view = View::default();
        let old = view.open("me", GAME);
        let Selection::Ask(mut waiting, _) = view.select("me", GAME, 0) else { panic!() };
        let new = view.open("me", OTHER_GAME);
        assert_eq!(outcome(&mut waiting), Some(Err(ReplayError::Superseded)), "told at once");
        view.settle(old, Some("me"), 0, Ok(figure(0, "monte_carlo", 0.5, 4096)));
        assert!(view.known.is_empty(), "the late figure of the other hand is not kept");
        assert!(view.is_current(new, Some("me")) && !view.is_current(old, Some("me")));
        assert!(matches!(view.select("me", OTHER_GAME, 0), Selection::Ask(..)), "decision 0 of the new hand is its own");

        // The page closes (or the player signs out).
        let mut view = View::default();
        let generation = view.open("me", GAME);
        let Selection::Ask(mut waiting, _) = view.select("me", GAME, 1) else { panic!() };
        view.settle(generation, Some("me"), 5, Ok(figure(5, "exact", 0.5, 990)));
        assert_eq!(view.known.len(), 1);
        view.close();
        assert_eq!(outcome(&mut waiting), Some(Err(ReplayError::Superseded)));
        assert!(view.known.is_empty() && view.game_id.is_none() && view.selected.is_none());
        view.settle(generation, Some("me"), 1, Ok(figure(1, "monte_carlo", 0.5, 4096)));
        assert!(view.known.is_empty());
        assert!(!view.is_current(generation, Some("me")));

        // Another account signs in while a read is on its way.
        let mut view = View::default();
        let generation = view.open("me", GAME);
        assert!(view.is_current(generation, Some("me")));
        assert!(!view.is_current(generation, Some("someone else")));
        assert!(!view.is_current(generation, None), "signed out");
        view.settle(generation, Some("someone else"), 0, Ok(figure(0, "monte_carlo", 0.5, 4096)));
        assert!(view.known.is_empty());
        // Asking as the other account starts a clean view.
        view.settle(generation, Some("me"), 0, Ok(figure(0, "monte_carlo", 0.5, 4096)));
        assert_eq!(view.known.len(), 1);
        assert!(matches!(view.select("someone else", GAME, 0), Selection::Ask(..)));
        assert!(view.known.is_empty(), "nothing of the first account is left");
    }
}
