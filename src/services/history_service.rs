// Hand history: `GET /api/players/me/hands` and `GET /api/games/{id}/history`.
//
// Shapes recorded from the staging server (December 2026):
//
// * The list answers `{history: [record..], pagination: {limit, offset,
//   hasMore, nextOffset}}`, newest first, `limit` 1-50.
// * The single hand answers `{history: [record], gameId, pagination}`; 404
//   "Hand not found" for a hand that is unknown, expired or was not dealt to
//   the caller, 400 "Invalid activity query" for an id that is not a UUID.
// * A record carries `tableName` (the cash table's or the tournament's
//   name) and `players[]` in seat order with `seat` (zero-based) and
//   `username`. Records written before the server kept these lack them, so
//   names are then looked up (see `table_title` and `player_names`) and
//   fall back to a short id.
// * `blindPosts[]` lists the forced posts actually made, in order (a short
//   stack posts less than the nominal blind). Older records have no such
//   list; their posts are not guessed from the nominal stakes.
// * `players[].paid` is what a player put in after refunds, `award` what the
//   pots paid them, so the net result is `award - paid`.
// * Blind posts are not in `actions`; an action's `chips` is the additional
//   amount committed by that action.
// * The list endpoint has no filter by format (query parameters other than
//   `limit` and `offset` are ignored), so the cash/tournament filter works
//   on the rows that have been loaded.
use std::cell::RefCell;
use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::services::api::{self, Auth};
use crate::services::auth_service;
use crate::services::protocol::CardDto;
use crate::types::PokerError;

/// Hands per page of the list (the server allows 1-50).
pub const PAGE_SIZE: u32 = 20;

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandAction {
    #[serde(default)]
    pub player_id: String,
    /// `fold`, `check`, `call`, `bet`, `raise` or `all_in`.
    #[serde(default)]
    pub action: String,
    /// Additional chips committed by this action.
    #[serde(default)]
    pub chips: f64,
    #[serde(default)]
    pub raised: bool,
    /// `pre_flop`, `flop`, `turn` or `river`.
    #[serde(default)]
    pub phase: String,
    /// Made by the server when the player's clock ran out.
    #[serde(default)]
    pub automatic: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Award {
    #[serde(default)]
    pub player_id: String,
    #[serde(default)]
    pub amount: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HandPot {
    #[serde(default)]
    pub amount: f64,
    #[serde(default)]
    pub eligible: Vec<String>,
    #[serde(default)]
    pub awards: Vec<Award>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShownHand {
    #[serde(default)]
    pub player_id: String,
    #[serde(default)]
    pub cards: Vec<CardDto>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HandPlayer {
    #[serde(default)]
    pub id: String,
    /// Missing on older records.
    #[serde(default)]
    pub username: Option<String>,
    /// Zero-based seat at the table. Missing on older records.
    #[serde(default)]
    pub seat: Option<u32>,
    /// Chips put into the pots (refunded chips are not included).
    #[serde(default)]
    pub paid: f64,
    /// Chips received from the pots.
    #[serde(default)]
    pub award: f64,
}

impl HandPlayer {
    pub fn net(&self) -> i64 {
        (self.award - self.paid).round() as i64
    }
}

/// A forced bet as it was actually posted.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlindPost {
    #[serde(default)]
    pub player_id: String,
    /// `small_blind` or `big_blind`.
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub amount: f64,
}

/// Which hands the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormatFilter {
    #[default]
    All,
    Cash,
    Tournament,
}

impl FormatFilter {
    pub fn admits(self, hand: &HandRecord) -> bool {
        match self {
            FormatFilter::All => true,
            FormatFilter::Cash => !hand.is_tournament(),
            FormatFilter::Tournament => hand.is_tournament(),
        }
    }

    /// The server's `format=` value.
    fn wire(self) -> Option<&'static str> {
        match self {
            FormatFilter::All => None,
            FormatFilter::Cash => Some("cash"),
            FormatFilter::Tournament => Some("tournament"),
        }
    }
}

/// Which game the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GameFilter {
    #[default]
    All,
    Holdem,
    Omaha,
}

impl GameFilter {
    /// The server's `gameType=` value.
    fn wire(self) -> Option<&'static str> {
        match self {
            GameFilter::All => None,
            GameFilter::Holdem => Some("texas_holdem"),
            GameFilter::Omaha => Some("omaha"),
        }
    }

    pub fn admits(self, hand: &HandRecord) -> bool {
        self.wire().is_none_or(|wire| hand.game_type == wire)
    }
}

/// The list request. The server refuses the whole query (400 "Invalid
/// activity query") for a parameter it does not know or one given twice, so
/// each of `limit`, `offset`, `format` and `gameType` appears at most once
/// and nothing else is sent.
fn hands_path(limit: u32, offset: u32, format: FormatFilter, game: GameFilter) -> String {
    let mut path = format!("/api/players/me/hands?limit={}&offset={}", limit.clamp(1, 50), offset);
    if let Some(format) = format.wire() {
        path.push_str("&format=");
        path.push_str(format);
    }
    if let Some(game) = game.wire() {
        path.push_str("&gameType=");
        path.push_str(game);
    }
    path
}

/// One completed hand.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandRecord {
    #[serde(default)]
    pub game_id: String,
    /// `texas_holdem` or `omaha`.
    #[serde(default)]
    pub game_type: String,
    /// `cash` or `tournament`.
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub dealer_id: Option<String>,
    #[serde(default)]
    pub small_blind_id: Option<String>,
    #[serde(default)]
    pub big_blind_id: Option<String>,
    #[serde(default)]
    pub small_blind: f64,
    #[serde(default)]
    pub big_blind: f64,
    #[serde(default)]
    pub actions: Vec<HandAction>,
    /// The hand had more actions than the server records.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub community_cards: Vec<CardDto>,
    /// Hands revealed at a contested showdown; empty for a fold win.
    #[serde(default)]
    pub showdown: Vec<ShownHand>,
    #[serde(default)]
    pub pots: Vec<HandPot>,
    /// Unmatched chips handed back.
    #[serde(default)]
    pub refunds: Vec<Award>,
    #[serde(default)]
    pub winners: Vec<Award>,
    #[serde(default)]
    pub table_id: String,
    /// Name of the cash table or tournament. Missing on older records.
    #[serde(default)]
    pub table_name: Option<String>,
    /// Forced posts as made. `None` on older records, which did not keep them.
    #[serde(default)]
    pub blind_posts: Option<Vec<BlindPost>>,
    #[serde(default)]
    pub hand_number: Option<u64>,
    /// Unix milliseconds.
    #[serde(default)]
    pub completed_at: Option<f64>,
    #[serde(default)]
    pub players: Vec<HandPlayer>,
    #[serde(default)]
    pub pot: f64,
    /// Tournament round, for multi-table tournament hands.
    #[serde(default)]
    pub round: Option<u64>,
    /// Tournament table number, for multi-table tournament hands.
    #[serde(default)]
    pub table_number: Option<u64>,
}

/// The four betting rounds in order, as `(wire name, label, board cards
/// visible once the round starts)`.
pub const STREETS: [(&str, &str, usize); 4] = [
    ("pre_flop", "Pre-flop", 0),
    ("flop", "Flop", 3),
    ("turn", "Turn", 4),
    ("river", "River", 5),
];

impl HandRecord {
    pub fn is_tournament(&self) -> bool {
        matches!(self.format.as_str(), "tournament" | "sit_n_go")
    }

    /// The recorded table or tournament name, if the record has one.
    pub fn recorded_title(&self) -> Option<String> {
        self.table_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    }

    /// Usernames the record itself carries, by player id.
    pub fn recorded_names(&self) -> HashMap<String, String> {
        self.players
            .iter()
            .filter_map(|player| {
                let name = player.username.as_deref().map(str::trim).filter(|name| !name.is_empty())?;
                Some((player.id.clone(), name.to_string()))
            })
            .collect()
    }

    /// The other players dealt in, in seat order, by name where the record
    /// has one (`None` for a player an older record does not name).
    pub fn opponents(&self, my_id: &str) -> Vec<Option<String>> {
        self.players
            .iter()
            .filter(|player| player.id != my_id)
            .map(|player| {
                player
                    .username
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            })
            .collect()
    }

    /// The nominal blind for a post type.
    pub fn nominal(&self, post: &BlindPost) -> f64 {
        if post.kind == "small_blind" {
            self.small_blind
        } else {
            self.big_blind
        }
    }

    pub fn went_to_showdown(&self) -> bool {
        !self.showdown.is_empty()
    }

    pub fn player(&self, player_id: &str) -> Option<&HandPlayer> {
        self.players.iter().find(|player| player.id == player_id)
    }

    /// Net chips won or lost by a player, if they were dealt in.
    pub fn net_for(&self, player_id: &str) -> Option<i64> {
        self.player(player_id).map(HandPlayer::net)
    }

    pub fn refund_for(&self, player_id: &str) -> i64 {
        self.refunds
            .iter()
            .filter(|refund| refund.player_id == player_id)
            .map(|refund| refund.amount)
            .sum::<f64>()
            .round() as i64
    }

    pub fn shown_cards(&self, player_id: &str) -> Option<&[CardDto]> {
        self.showdown
            .iter()
            .find(|shown| shown.player_id == player_id)
            .map(|shown| shown.cards.as_slice())
    }

    /// "Button", "Small blind", "Big blind" for the seats the record names.
    /// Heads-up the button is also the small blind.
    pub fn positions(&self, player_id: &str) -> Vec<&'static str> {
        let is = |seat: &Option<String>| seat.as_deref() == Some(player_id);
        let mut out = Vec::new();
        if is(&self.dealer_id) {
            out.push("Button");
        }
        if is(&self.small_blind_id) {
            out.push("Small blind");
        }
        if is(&self.big_blind_id) {
            out.push("Big blind");
        }
        out
    }

    /// Actions of one betting round, in order.
    pub fn actions_in<'a>(&'a self, phase: &'a str) -> impl Iterator<Item = &'a HandAction> + 'a {
        self.actions.iter().filter(move |action| action.phase == phase)
    }

    /// "5/10".
    pub fn blinds(&self) -> String {
        format!(
            "{}/{}",
            crate::utils::format::chips(self.small_blind.round() as i64),
            crate::utils::format::chips(self.big_blind.round() as i64)
        )
    }

    /// RFC 3339 time the hand finished, for `format::timestamp`.
    pub fn completed_text(&self) -> Option<String> {
        let millis = self.completed_at? as i64;
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
            .map(|moment| moment.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    }
}

/// "Texas Hold'em" for `texas_holdem`.
pub fn game_label(game_type: &str) -> String {
    match game_type {
        "texas_holdem" => "Texas Hold'em".to_string(),
        "omaha" => "Omaha".to_string(),
        "omaha_hi_lo" => "Omaha Hi-Lo".to_string(),
        other => crate::utils::format::field_label(other),
    }
}

/// "Cash game" / "Tournament".
pub fn format_label(format: &str) -> &'static str {
    match format {
        "tournament" | "sit_n_go" => "Tournament",
        _ => "Cash game",
    }
}

/// What an action did, without the player's name: "calls 5", "raises,
/// adding 40", "goes all-in for 990".
pub fn action_text(action: &HandAction) -> String {
    let chips = crate::utils::format::chips(action.chips.round() as i64);
    match action.action.as_str() {
        "fold" => "folds".to_string(),
        "check" => "checks".to_string(),
        "call" => format!("calls {}", chips),
        "bet" => format!("bets {}", chips),
        "raise" => format!("raises, adding {}", chips),
        "all_in" if action.raised => format!("goes all-in for {} (a raise)", chips),
        "all_in" => format!("goes all-in for {}", chips),
        other if action.chips > 0.0 => {
            format!("{} {}", crate::utils::format::field_label(other).to_lowercase(), chips)
        }
        other => crate::utils::format::field_label(other).to_lowercase(),
    }
}

/// What a forced post did, without the player's name: "posts the small
/// blind (5)", or "posts 3 of the 10 big blind (all they had)" when short.
pub fn post_text(post: &BlindPost, nominal: f64) -> String {
    let blind = match post.kind.as_str() {
        "small_blind" => "small blind".to_string(),
        "big_blind" => "big blind".to_string(),
        other => crate::utils::format::field_label(other).to_lowercase(),
    };
    let chips = |amount: f64| crate::utils::format::chips(amount.round() as i64);
    if nominal > 0.0 && post.amount < nominal {
        format!("posts {} of the {} {} (a short stack)", chips(post.amount), chips(nominal), blind)
    } else {
        format!("posts the {} ({})", blind, chips(post.amount))
    }
}

/// "vs bob", "vs bob, carol and 2 more". Players an older record does not
/// name are counted, not shown as ids.
pub fn opponents_text(opponents: &[Option<String>]) -> String {
    let named: Vec<&str> = opponents.iter().flatten().map(String::as_str).collect();
    let unnamed = opponents.len() - named.len();
    let plural = |count: usize, word: &str| {
        if count == 1 { format!("1 {}", word) } else { format!("{} {}s", count, word) }
    };
    if opponents.is_empty() {
        return String::new();
    }
    if named.is_empty() {
        return format!("vs {}", plural(unnamed, "player"));
    }
    let shown = named.len().min(3);
    let rest = named.len() - shown + unnamed;
    let mut text = format!("vs {}", named[..shown].join(", "));
    if rest > 0 {
        text.push_str(&format!(" and {} more", rest));
    }
    text
}

/// "Main pot" for the first pot, "Side pot 1" and so on after it.
pub fn pot_label(index: usize, count: usize) -> String {
    match (index, count) {
        (0, 1) => "Pot".to_string(),
        (0, _) => "Main pot".to_string(),
        (n, _) => format!("Side pot {}", n),
    }
}

/// Stand-in for a player whose name cannot be looked up.
pub fn short_player(player_id: &str) -> String {
    format!("Player {}", player_id.chars().take(6).collect::<String>())
}

/// One page of the signed-in player's hands.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HandPage {
    pub hands: Vec<HandRecord>,
    pub has_more: bool,
    /// Offset of the next page, when there is one.
    pub next_offset: Option<u32>,
}

fn page_from(value: &Value, offset: u32) -> Result<HandPage, PokerError> {
    let list = value
        .get("history")
        .or_else(|| value.get("hands"))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let hands: Vec<HandRecord> = serde_json::from_value(list).map_err(PokerError::SerializationError)?;
    let pagination = value.get("pagination");
    let has_more = pagination
        .and_then(|p| p.get("hasMore"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let next_offset = pagination
        .and_then(|p| p.get("nextOffset"))
        .and_then(Value::as_u64)
        .map(|next| next as u32)
        .or_else(|| has_more.then(|| offset + hands.len() as u32));
    Ok(HandPage { hands, has_more: has_more && next_offset.is_some(), next_offset })
}

/// Completed hands dealt to the signed-in player, newest first, filtered by
/// the server.
pub async fn fetch_hands(limit: u32, offset: u32, format: FormatFilter, game: GameFilter) -> Result<HandPage, PokerError> {
    let value: Value = api::get(&hands_path(limit, offset, format, game), Auth::Bearer).await?;
    page_from(&value, offset)
}

/// What to say when the server refuses the list's query
/// (`400 INVALID_ACTIVITY_QUERY`, `field` = the parameter it rejects).
/// `None` for any other error.
pub fn query_refusal(error: &PokerError) -> Option<String> {
    if api::error_code(error).as_deref() != Some("INVALID_ACTIVITY_QUERY") {
        return None;
    }
    Some(query_refusal_text(api::error_field(error).as_deref()))
}

fn query_refusal_text(field: Option<&str>) -> String {
    let what = match field {
        Some("format") => "the cash or tournament filter".to_string(),
        Some("gameType") => "the game filter".to_string(),
        Some("tableId") => "the table filter".to_string(),
        Some("limit") | Some("offset") => "the page position".to_string(),
        Some(other) if !other.is_empty() => format!("the setting \"{}\"", other),
        _ => "one of the filters".to_string(),
    };
    format!("The server did not accept {} of this list. Choose the filter again, or reload the page.", what)
}

/// Whether text looks like a game id (a UUID), which is all the server accepts.
pub fn is_game_id(text: &str) -> bool {
    uuid::Uuid::parse_str(text.trim()).is_ok()
}

fn is_not_available(error: &PokerError) -> bool {
    // `400 INVALID_ACTIVITY_QUERY` for an id the server does not accept.
    api::error_code(error).as_deref() == Some("INVALID_ACTIVITY_QUERY")
        || matches!(error, PokerError::GameError(message)
        if message.contains("Hand not found")
            || message.contains("Invalid activity query")
            || message.starts_with("Request failed with status 404")
            || message.starts_with("Request failed with status 400"))
}

/// One hand. `Ok(None)` when the server will not show it: a valid id that is
/// unknown, older than the history window or not dealt to the signed-in
/// player (404 for all three), or a malformed id (400, and not even sent
/// from here).
pub async fn fetch_hand(game_id: &str) -> Result<Option<HandRecord>, PokerError> {
    let game_id = game_id.trim();
    if !is_game_id(game_id) {
        return Ok(None);
    }
    let path = format!("/api/games/{}/history", game_id);
    match api::get::<Value>(&path, Auth::Bearer).await {
        Ok(value) => {
            let first = value
                .get("history")
                .and_then(Value::as_array)
                .and_then(|list| list.first())
                .cloned();
            match first {
                Some(record) => serde_json::from_value(record)
                    .map(Some)
                    .map_err(PokerError::SerializationError),
                None => Ok(None),
            }
        }
        Err(error) if is_not_available(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

thread_local! {
    /// Table or tournament name by table id; `None` once a lookup has failed.
    static TABLE_TITLES: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
    /// Public display name by player id; `None` for a private profile.
    static PLAYER_NAMES: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
}

/// Name out of a `GET /api/tables/{id}` answer: the tournament's name for a
/// tournament table, the table's own name otherwise.
fn title_in(table: &Value) -> Option<String> {
    let name = |value: Option<&Value>| {
        value
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    };
    name(table.get("tournament")).or_else(|| name(table.get("config")))
}

/// The name of the table (or tournament) a hand was played at, for an older
/// record without `tableName`: this asks the table, and a table that no
/// longer exists has no name. Current records never need it.
pub async fn table_title(table_id: &str) -> Option<String> {
    if table_id.is_empty() {
        return None;
    }
    if let Some(known) = TABLE_TITLES.with(|titles| titles.borrow().get(table_id).cloned()) {
        return known;
    }
    let found = match api::get::<Value>(&format!("/api/tables/{}", table_id), Auth::Bearer).await {
        Ok(table) => title_in(&table),
        // Do not remember a network failure as "has no name".
        Err(PokerError::NetworkError(_)) => return None,
        Err(_) => None,
    };
    TABLE_TITLES.with(|titles| titles.borrow_mut().insert(table_id.to_string(), found.clone()));
    found
}

/// Names for the players of a hand. The record's own usernames come first;
/// the lookups below only run for players an older record does not name
/// (the signed-in player is known, anyone else only with a public profile).
pub async fn player_names(record: &HandRecord) -> HashMap<String, String> {
    let me = auth_service::stored_user();
    let mut names = record.recorded_names();
    for player in &record.players {
        if names.contains_key(&player.id) {
            continue;
        }
        if let Some(me) = me.as_ref().filter(|me| me.id.to_string() == player.id) {
            names.insert(player.id.clone(), me.username.clone());
            continue;
        }
        // A name already learned at a table or tournament in this session.
        if let Some(name) = crate::services::tournament_service::known_name(&player.id) {
            names.insert(player.id.clone(), name);
            continue;
        }
        let known = PLAYER_NAMES.with(|cache| cache.borrow().get(&player.id).cloned());
        let name = match known {
            Some(name) => name,
            None => {
                let path = format!("/api/profiles/{}", player.id);
                let looked_up = match api::get::<Value>(&path, Auth::Bearer).await {
                    Ok(profile) => profile
                        .get("displayName")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string),
                    Err(PokerError::NetworkError(_)) => continue,
                    Err(_) => None,
                };
                PLAYER_NAMES.with(|cache| cache.borrow_mut().insert(player.id.clone(), looked_up.clone()));
                looked_up
            }
        };
        if let Some(name) = name {
            names.insert(player.id.clone(), name);
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A hand as the server records it now (staging, guide refresh).
    fn named_hand() -> Value {
        json!({"tableName":"pt hist 9v68j",
            "blindPosts":[{"playerId":A,"type":"small_blind","amount":5},{"playerId":B,"type":"big_blind","amount":4}],
            "gameId":"6db7daa2-269b-402e-a62c-c8b57f2a1bdf","gameType":"texas_holdem","format":"cash",
            "dealerId":A,"smallBlindId":A,"bigBlindId":B,"smallBlind":5,"bigBlind":10,"actions":[],
            "tableId":"e4288e6a-ed00-4807-a044-788c797b9cbe","handNumber":3,"completedAt":1798462056175i64,
            "players":[{"id":A,"username":"pt_r3_a","seat":0,"paid":5,"award":9},
                       {"id":B,"username":"pt_r3_b","seat":2,"paid":4,"award":0}],"pot":9})
    }

    #[test]
    fn reads_names_seats_and_actual_posts() {
        let hand: HandRecord = serde_json::from_value(named_hand()).unwrap();
        assert_eq!(hand.recorded_title().as_deref(), Some("pt hist 9v68j"));
        assert_eq!(hand.players[1].seat, Some(2));
        assert_eq!(hand.recorded_names().get(B).map(String::as_str), Some("pt_r3_b"));
        assert_eq!(hand.opponents(A), vec![Some("pt_r3_b".to_string())]);
        let posts = hand.blind_posts.clone().expect("posts are recorded");
        assert_eq!(post_text(&posts[0], hand.nominal(&posts[0])), "posts the small blind (5)");
        // A short stack posts what it has, not the nominal blind.
        assert_eq!(post_text(&posts[1], hand.nominal(&posts[1])), "posts 4 of the 10 big blind (a short stack)");
    }

    #[test]
    fn older_records_have_no_names_or_posts() {
        let hand: HandRecord = serde_json::from_value(all_in_hand()).unwrap();
        assert_eq!(hand.recorded_title(), None);
        assert_eq!(hand.blind_posts, None, "missing, as opposed to an empty list");
        assert!(hand.recorded_names().is_empty());
        assert_eq!(hand.players[0].seat, None);
        assert_eq!(hand.opponents(A), vec![None]);
        assert_eq!(opponents_text(&hand.opponents(A)), "vs 1 player");
    }

    #[test]
    fn opponents_are_named_and_the_rest_counted() {
        let name = |text: &str| Some(text.to_string());
        assert_eq!(opponents_text(&[]), "");
        assert_eq!(opponents_text(&[name("bob")]), "vs bob");
        assert_eq!(opponents_text(&[name("bob"), None, name("carol")]), "vs bob, carol and 1 more");
        assert_eq!(
            opponents_text(&[name("a"), name("b"), name("c"), name("d"), name("e")]),
            "vs a, b, c and 2 more"
        );
        assert_eq!(opponents_text(&[None, None]), "vs 2 players");
    }

    #[test]
    fn format_filter() {
        let cash: HandRecord = serde_json::from_value(named_hand()).unwrap();
        let tournament = HandRecord { format: "tournament".to_string(), ..cash.clone() };
        assert!(GameFilter::All.admits(&cash) && GameFilter::Holdem.admits(&cash) && !GameFilter::Omaha.admits(&cash));
        assert_eq!(hands_path(20, 0, FormatFilter::All, GameFilter::All), "/api/players/me/hands?limit=20&offset=0");
        assert_eq!(hands_path(99, 40, FormatFilter::Cash, GameFilter::All), "/api/players/me/hands?limit=50&offset=40&format=cash");
        assert_eq!(
            hands_path(20, 0, FormatFilter::Tournament, GameFilter::Omaha),
            "/api/players/me/hands?limit=20&offset=0&format=tournament&gameType=omaha"
        );
        assert_eq!(hands_path(20, 0, FormatFilter::All, GameFilter::Holdem), "/api/players/me/hands?limit=20&offset=0&gameType=texas_holdem");
        assert!(FormatFilter::All.admits(&cash) && FormatFilter::All.admits(&tournament));
        assert!(FormatFilter::Cash.admits(&cash) && !FormatFilter::Cash.admits(&tournament));
        assert!(FormatFilter::Tournament.admits(&tournament) && !FormatFilter::Tournament.admits(&cash));
    }

    const A: &str = "eb031236-c985-4a1c-8b32-65a99224ee27";
    const B: &str = "b89be3c5-b9fa-48d5-bb99-bcdf33af91e4";

    /// The all-in hand recorded from staging: A shoves 990 into B's 300 stack.
    fn all_in_hand() -> Value {
        json!({"gameId":"4cb6e96e-33ec-4d31-a88b-d19dec32c5ab","gameType":"texas_holdem","format":"cash",
            "dealerId":A,"smallBlindId":A,"bigBlindId":B,"smallBlind":5,
            "actions":[
                {"playerId":A,"action":"all_in","chips":990,"raised":true,"phase":"pre_flop","automatic":false},
                {"playerId":B,"action":"call","chips":295,"raised":false,"phase":"pre_flop","automatic":false}],
            "truncated":false,
            "communityCards":[{"suit":"clubs","rank":"10"},{"suit":"spades","rank":"3"},{"suit":"hearts","rank":"A"},{"suit":"clubs","rank":"7"},{"suit":"diamonds","rank":"2"}],
            "showdown":[{"playerId":A,"cards":[{"suit":"hearts","rank":"8"},{"suit":"diamonds","rank":"Q"}]},
                        {"playerId":B,"cards":[{"suit":"clubs","rank":"A"},{"suit":"hearts","rank":"10"}]}],
            "pots":[{"amount":610,"eligible":[A,B],"awards":[{"playerId":B,"amount":610}]}],
            "refunds":[{"playerId":A,"amount":690}],
            "winners":[{"playerId":B,"amount":610}],
            "tableId":"41de68a4-855d-46ea-9d76-4624e7e658ea","handNumber":3,"completedAt":1798410332956i64,"bigBlind":10,
            "players":[{"id":A,"paid":305,"award":0},{"id":B,"paid":305,"award":610}],"pot":610})
    }

    #[test]
    fn parses_a_recorded_hand() {
        let hand: HandRecord = serde_json::from_value(all_in_hand()).unwrap();
        assert_eq!(hand.game_type, "texas_holdem");
        assert!(!hand.is_tournament());
        assert!(hand.went_to_showdown());
        assert_eq!(hand.blinds(), "5/10");
        assert_eq!(hand.pot, 610.0);
        assert_eq!(hand.hand_number, Some(3));
        assert_eq!(hand.net_for(A), Some(-305));
        assert_eq!(hand.net_for(B), Some(305));
        assert_eq!(hand.net_for("someone-else"), None);
        assert_eq!(hand.refund_for(A), 690);
        assert_eq!(hand.refund_for(B), 0);
        assert_eq!(hand.positions(A), vec!["Button", "Small blind"]);
        assert_eq!(hand.positions(B), vec!["Big blind"]);
        assert_eq!(hand.shown_cards(B).map(|cards| cards.len()), Some(2));
        assert_eq!(hand.actions_in("pre_flop").count(), 2);
        assert_eq!(hand.actions_in("flop").count(), 0);
        assert_eq!(hand.completed_text().as_deref(), Some("2026-12-27T22:25:32Z"));
        assert_eq!((hand.round, hand.table_number), (None, None));
    }

    #[test]
    fn tolerates_missing_and_extra_fields() {
        let hand: HandRecord = serde_json::from_value(json!({
            "gameId": "x", "format": "tournament", "round": 4, "tableNumber": 2, "truncated": true,
            "somethingNew": {"a": 1}
        }))
        .unwrap();
        assert!(hand.is_tournament() && hand.truncated);
        assert_eq!((hand.round, hand.table_number), (Some(4), Some(2)));
        assert!(!hand.went_to_showdown());
        assert_eq!(hand.completed_text(), None);
    }

    #[test]
    fn reads_pages() {
        let value = json!({"history":[all_in_hand(), all_in_hand()],
            "pagination":{"limit":2,"offset":0,"hasMore":true,"nextOffset":2}});
        let page = page_from(&value, 0).unwrap();
        assert_eq!(page.hands.len(), 2);
        assert_eq!((page.has_more, page.next_offset), (true, Some(2)));

        let last = json!({"history":[],"pagination":{"limit":5,"offset":0,"hasMore":false,"nextOffset":null}});
        let page = page_from(&last, 0).unwrap();
        assert!(page.hands.is_empty());
        assert_eq!((page.has_more, page.next_offset), (false, None));

        // `hasMore` without `nextOffset`: continue after what was received.
        let odd = json!({"history":[all_in_hand()],"pagination":{"hasMore":true}});
        assert_eq!(page_from(&odd, 20).unwrap().next_offset, Some(21));
    }

    #[test]
    fn words_actions() {
        let action = |name: &str, chips: f64, raised: bool| HandAction {
            action: name.to_string(),
            chips,
            raised,
            ..Default::default()
        };
        assert_eq!(action_text(&action("fold", 0.0, false)), "folds");
        assert_eq!(action_text(&action("check", 0.0, false)), "checks");
        assert_eq!(action_text(&action("call", 5.0, false)), "calls 5");
        assert_eq!(action_text(&action("bet", 20.0, true)), "bets 20");
        assert_eq!(action_text(&action("raise", 1040.0, true)), "raises, adding 1,040");
        assert_eq!(action_text(&action("all_in", 990.0, true)), "goes all-in for 990 (a raise)");
        assert_eq!(action_text(&action("all_in", 80.0, false)), "goes all-in for 80");
        assert_eq!(action_text(&action("post_ante", 2.0, false)), "post ante 2");
    }

    #[test]
    fn labels() {
        assert_eq!(game_label("texas_holdem"), "Texas Hold'em");
        assert_eq!(game_label("omaha"), "Omaha");
        assert_eq!(format_label("tournament"), "Tournament");
        assert_eq!(format_label("cash"), "Cash game");
        assert_eq!(pot_label(0, 1), "Pot");
        assert_eq!(pot_label(0, 2), "Main pot");
        assert_eq!(pot_label(2, 3), "Side pot 2");
        assert_eq!(short_player(B), "Player b89be3");
    }

    #[test]
    fn recognises_game_ids_and_unavailable_hands() {
        assert!(is_game_id(" 4cb6e96e-33ec-4d31-a88b-d19dec32c5ab "));
        assert!(!is_game_id("nope"));
        assert!(is_not_available(&PokerError::GameError("Hand not found".to_string())));
        assert!(is_not_available(&PokerError::GameError("Invalid activity query".to_string())));
        assert!(query_refusal_text(Some("format")).contains("the cash or tournament filter"));
        assert!(query_refusal_text(Some("bogus")).contains("the setting \"bogus\""));
        assert!(query_refusal_text(None).contains("one of the filters"));
        assert_eq!(query_refusal(&PokerError::GameError("Hand not found".to_string())), None);
        assert!(!is_not_available(&PokerError::GameError("Too many requests. Wait a moment and try again.".to_string())));
        assert!(!is_not_available(&PokerError::NetworkError("down".to_string())));
    }

    #[test]
    fn finds_table_and_tournament_names() {
        assert_eq!(title_in(&json!({"config": {"name": "pt hist f2kx0"}})).as_deref(), Some("pt hist f2kx0"));
        assert_eq!(
            title_in(&json!({"config": {"name": "Tournament table"}, "tournament": {"name": "pt sh tour"}})).as_deref(),
            Some("pt sh tour")
        );
        assert_eq!(title_in(&json!({"config": {"name": "  "}})), None);
    }
}
