// Cash-game matchmaking (`/api/matchmaking`, player token, JSON bodies, no
// query parameters, UUIDs for ids, integer Unix milliseconds for times):
//
// * `GET /api/matchmaking`: the private status `{serverTime, preferences,
//   ticket, lastMatch}`; `ticket` and `lastMatch` may be null.
// * `POST /preferences` with any subset of the settings: the updated status.
// * `POST /quick-seat {idempotencyKey, preferences?}`: a funded seat receipt
//   `{id, state: "seated", tableId, seatIndex, buyIn, createdAt,
//   sourceTableId}`. It RESERVES WALLET CHIPS.
// * `POST /queue {tableId?, startsAt?, preferences?}`: the status with a
//   ticket. With a table id it is that table's waitlist, without one it is
//   general interest; `startsAt` up to seven days ahead makes it scheduled.
// * `POST /accept {ticketId}`: a funded seat receipt. It RESERVES WALLET
//   CHIPS. The ticket id is the idempotency key.
// * `POST /cancel {ticketId}`: the status without the ticket.
// * `POST /consolidation {tableId, enabled}`: `{tableId, enabled}` for the
//   player's current funded seat at that table.
//
// Money rules this file keeps (the pages on top must keep theirs: ask the
// player to confirm the amount before `quick_seat` or `accept`):
//
// * One idempotency key per action, and the same body on every retry of it.
//   The attempt (key and body, nothing secret) is kept in session storage
//   until the server gives a definite answer, so a reload retries the same
//   request and never a new one.
// * An uncertain result (`409 MATCH_PENDING`, a lost response, a 5xx without
//   one of the known codes, `lastMatch.state` pending or unknown) never
//   leads to a second buy-in. `begin_quick_seat` refuses to start another
//   attempt while one is unresolved; the way out is `refresh()` (and the
//   table list and wallet), or sending the SAME attempt again.
// * Nothing here funds a seat by itself: `refresh()` only reads.
// * A seat that came from Quick Seat or Accept is already funded.
//   `funded_seat(table_id)` says so to the table page, which must then
//   never show or send a buy-in for it.
//
// Consolidation consent is read with `GET /api/matchmaking?tableId=`
// (`read_consolidation`): true/false is the choice stored for the player's
// seat there, null means no active public cash seat. `consolidation()` is
// the last value known in this browser session (from that read, from the
// `autoConsolidate` setting a matched seat was funded with, or from the
// last `set_consolidation` answer); `None` is unknown or no seat.
use std::cell::RefCell;
use std::collections::HashMap;

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// Fired on `window` (plain event) whenever the kept status, the unresolved
/// attempt or a consent changed. Read `status()` again.
pub const STATE_EVENT: &str = "primo-matchmaking-state";

/// The shell re-announces the notification socket's `matchmaking_changed`
/// frame under this name: whoever shows a ticket calls `refresh()`.
pub const CHANGED_EVENT: &str = "primo-matchmaking";

const BASE: &str = "/api/matchmaking";
const ATTEMPT_KEY: &str = "primo_poker_match_attempt";
const CONSENT_KEY: &str = "primo_poker_match_consent";
/// The longest a schedule may lie ahead (milliseconds).
pub const SCHEDULE_MAX_MS: f64 = 7.0 * 86_400_000.0;
/// The largest chip amount the service accepts anywhere.
pub const CHIPS_MAX: u64 = 1_000_000;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// The settings a match is looked for with.
#[derive(Debug, Clone, PartialEq)]
pub struct Terms {
    /// `texas_holdem` or `omaha`.
    pub game_type: String,
    /// `no_limit` or `pot_limit`.
    pub betting_structure: String,
    pub small_blind: u64,
    pub big_blind: u64,
    pub max_players: u8,
    pub buy_in: u64,
    pub auto_consolidate: bool,
}

impl Default for Terms {
    fn default() -> Self {
        Terms {
            game_type: "texas_holdem".to_string(),
            betting_structure: "no_limit".to_string(),
            small_blind: 1,
            big_blind: 2,
            max_players: 6,
            buy_in: 100,
            auto_consolidate: false,
        }
    }
}

impl Terms {
    fn from_value(value: &Value) -> Terms {
        let fallback = Terms::default();
        let text = |key: &str, default: String| {
            value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string).unwrap_or(default)
        };
        let number = |key: &str, default: u64| whole(value.get(key)).unwrap_or(default);
        Terms {
            game_type: text("gameType", fallback.game_type),
            betting_structure: text("bettingStructure", fallback.betting_structure),
            small_blind: number("smallBlind", fallback.small_blind),
            big_blind: number("bigBlind", fallback.big_blind),
            max_players: number("maxPlayers", u64::from(fallback.max_players)).min(255) as u8,
            buy_in: number("buyIn", fallback.buy_in),
            auto_consolidate: value.get("autoConsolidate").and_then(Value::as_bool).unwrap_or(false),
        }
    }

    /// The whole set as the server spells it.
    pub fn to_value(&self) -> Value {
        json!({
            "gameType": self.game_type,
            "bettingStructure": self.betting_structure,
            "smallBlind": self.small_blind,
            "bigBlind": self.big_blind,
            "maxPlayers": self.max_players,
            "buyIn": self.buy_in,
            "autoConsolidate": self.auto_consolidate,
        })
    }

    /// What the server would refuse, as `(field, sentence)`; `None` when the
    /// settings satisfy 1 <= small blind <= big blind <= buy-in <= 1,000,000,
    /// 2 to 10 seats and a known game.
    pub fn problem(&self) -> Option<(&'static str, String)> {
        if !matches!(self.game_type.as_str(), "texas_holdem" | "omaha") {
            return Some(("gameType", "Choose Texas Hold'em or Omaha.".to_string()));
        }
        if !matches!(self.betting_structure.as_str(), "no_limit" | "pot_limit") {
            return Some(("bettingStructure", "Choose no limit or pot limit.".to_string()));
        }
        if self.small_blind < 1 {
            return Some(("smallBlind", "The small blind is at least 1 chip.".to_string()));
        }
        if self.big_blind < self.small_blind {
            return Some(("bigBlind", "The big blind cannot be smaller than the small blind.".to_string()));
        }
        if self.big_blind > CHIPS_MAX {
            return Some(("bigBlind", "The big blind cannot be more than 1,000,000 chips.".to_string()));
        }
        if !(2..=10).contains(&self.max_players) {
            return Some(("maxPlayers", "A table has 2 to 10 seats.".to_string()));
        }
        if self.buy_in < self.big_blind {
            return Some(("buyIn", "The buy-in cannot be smaller than the big blind.".to_string()));
        }
        if self.buy_in > CHIPS_MAX {
            return Some(("buyIn", "The buy-in cannot be more than 1,000,000 chips.".to_string()));
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TicketState {
    /// The requested start lies ahead.
    Scheduled,
    /// In the queue; `position` is set.
    Waiting,
    /// A seat is held for the player until `expires_at`.
    Offered,
    /// A state this client does not know (a newer server).
    Other(String),
}

impl TicketState {
    fn parse(text: &str) -> TicketState {
        match text {
            "scheduled" => TicketState::Scheduled,
            "waiting" => TicketState::Waiting,
            "offered" => TicketState::Offered,
            other => TicketState::Other(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub ticket_id: String,
    pub state: TicketState,
    /// The table waited for or offered; `None` for general interest that
    /// has no table yet.
    pub table_id: Option<String>,
    pub starts_at: f64,
    /// When the ticket (or, once offered, the held seat) lapses.
    pub expires_at: f64,
    /// One-based place in the queue while waiting.
    pub position: Option<u32>,
    /// The settings the ticket was made with (a snapshot).
    pub preferences: Terms,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchState {
    /// The server has not heard back from the table yet.
    Pending,
    /// Still not confirmed after a minute.
    Unknown,
    Seated,
    Cancelled,
    Failed,
    Other(String),
}

impl MatchState {
    fn parse(text: &str) -> MatchState {
        match text {
            "pending" => MatchState::Pending,
            "unknown" => MatchState::Unknown,
            "seated" => MatchState::Seated,
            "cancelled" => MatchState::Cancelled,
            "failed" => MatchState::Failed,
            other => MatchState::Other(other.to_string()),
        }
    }

    /// The outcome is not known: no second buy-in may be started.
    pub fn uncertain(&self) -> bool {
        matches!(self, MatchState::Pending | MatchState::Unknown)
    }
}

/// The most recent funding attempt the server knows (kept about 24 hours).
#[derive(Debug, Clone, PartialEq)]
pub struct LastMatch {
    /// The receipt id: the idempotency key or ticket id of the attempt.
    pub id: String,
    pub table_id: String,
    /// The table the player was moved from (consolidation), else `None`.
    pub source_table_id: Option<String>,
    pub created_at: f64,
    pub state: MatchState,
    pub seat_index: Option<u32>,
    pub buy_in: Option<u64>,
    /// For a failed or cancelled attempt: the code and sentence it ended with.
    pub code: Option<String>,
    pub message: Option<String>,
}

/// What the table itself says about the player's seat right now
/// (`currentSeat.state`). Unlike `lastMatch`, which is a receipt of how a
/// request ended, this is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatState {
    /// Moved here: a NEW table socket must connect before the deadline
    /// (30 seconds); a spectator socket that is already open does not count.
    AwaitingArrival,
    /// Seated. With a deadline the seat is held without a table connection
    /// (120 seconds, renewed by a manual action); connecting clears it.
    Seated,
    /// The last table socket closed: reconnect before the deadline (30 s).
    Disconnected,
    /// No funded seat at that table. Refresh wallet and table before a
    /// buy-in is offered; never send one automatically.
    Absent,
    /// The server could not read the table: read again before offering a
    /// buy-in or changing consent.
    Unknown,
}

impl SeatState {
    fn parse(text: &str) -> SeatState {
        match text {
            "awaiting_arrival" => SeatState::AwaitingArrival,
            "seated" => SeatState::Seated,
            "disconnected" => SeatState::Disconnected,
            "absent" => SeatState::Absent,
            // A state this client does not know is not a seat it may rely on.
            _ => SeatState::Unknown,
        }
    }

    /// The player holds a funded seat there (chips are at the table).
    pub fn funded(self) -> bool {
        matches!(self, SeatState::AwaitingArrival | SeatState::Seated | SeatState::Disconnected)
    }
}

/// `currentSeat` of `GET /api/matchmaking[?tableId=]`.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentSeat {
    pub table_id: String,
    pub state: SeatState,
    /// Zero-based; `None` for absent and unknown.
    pub seat_index: Option<u32>,
    /// Unix ms on the SERVER's clock; `None` when no timer applies.
    pub expires_at: Option<f64>,
}

/// One live-seat answer together with the clocks needed for a countdown.
#[derive(Debug, Clone, PartialEq)]
pub struct SeatRead {
    pub seat: CurrentSeat,
    /// The server's clock when it answered (Unix ms).
    pub server_time: f64,
    /// This browser's clock when the answer arrived (Unix ms).
    pub received_at: f64,
}

impl SeatRead {
    /// Whole seconds until the seat's deadline on the server's clock
    /// (`now` is this browser's `Date.now()`); `None` without a deadline.
    pub fn seconds_left(&self, now: f64) -> Option<u64> {
        let deadline = self.seat.expires_at?;
        let left = deadline - (self.server_time + (now - self.received_at).max(0.0));
        Some(if left.is_finite() && left > 0.0 { (left / 1000.0).ceil() as u64 } else { 0 })
    }
}

/// What a status answer means for the "already funded" receipt kept for the
/// table of `lastMatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatVerdict {
    /// The live seat confirms the receipt.
    Funded,
    /// The table says there is no seat: the receipt describes nothing.
    Released,
    /// Nothing live was said about that table: neither add nor remove.
    Unconfirmed,
}

/// `lastMatch` can stay `seated` after the seat was released (a missed
/// arrival, an idle REST-only seat): only `currentSeat` for the same table
/// decides.
pub fn seat_verdict(last: &LastMatch, current: Option<&CurrentSeat>) -> SeatVerdict {
    if last.state != MatchState::Seated {
        return SeatVerdict::Unconfirmed;
    }
    match current.filter(|seat| seat.table_id == last.table_id).map(|seat| seat.state) {
        Some(state) if state.funded() => SeatVerdict::Funded,
        Some(SeatState::Absent) => SeatVerdict::Released,
        _ => SeatVerdict::Unconfirmed,
    }
}

/// A funded seat.
#[derive(Debug, Clone, PartialEq)]
pub struct Receipt {
    pub id: String,
    pub table_id: String,
    pub seat_index: Option<u32>,
    pub buy_in: Option<u64>,
    pub created_at: f64,
    pub source_table_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// The server's clock when it answered (Unix ms).
    pub server_time: f64,
    pub preferences: Terms,
    pub ticket: Option<Ticket>,
    pub last_match: Option<LastMatch>,
    /// The live seat this answer reported: at the latest match destination,
    /// or at the table asked for with `?tableId=`. `None`: nothing was
    /// checked (no destination, or a write's answer, which may omit it).
    pub current_seat: Option<CurrentSeat>,
    /// This browser's clock when the answer arrived (Unix ms).
    pub received_at: f64,
}

impl Status {
    /// The server's clock now: its time when it answered plus what has
    /// passed here since. A browser clock that went backwards counts as no
    /// time passed.
    pub fn server_now(&self, now: f64) -> f64 {
        self.server_time + (now - self.received_at).max(0.0)
    }

    /// Whole seconds until `deadline` on the server's clock, never negative.
    pub fn seconds_until(&self, deadline: f64, now: f64) -> u64 {
        let left = deadline - self.server_now(now);
        if left.is_finite() && left > 0.0 { (left / 1000.0).ceil() as u64 } else { 0 }
    }

    /// The ticket, unless its time has run out on the server's clock (the
    /// server removes it then; until the next read says so it is shown as
    /// expired, never as something that can still be accepted).
    pub fn live_ticket(&self, now: f64) -> Option<&Ticket> {
        self.ticket.as_ref().filter(|ticket| ticket.expires_at > self.server_now(now))
    }
}

/// What became of a ticket that an earlier status showed, judged from a
/// later status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketEnd {
    /// It is still the open request.
    Open,
    /// It was accepted (here or on another device): the seat is the last match.
    Accepted,
    /// Its time ran out: the offer's minute, or the request's half hour.
    RanOut,
    /// It was cancelled or declined before its time.
    Closed,
}

pub fn ticket_end(before: &Ticket, after: &Status) -> TicketEnd {
    if after.ticket.as_ref().is_some_and(|ticket| ticket.ticket_id == before.ticket_id) {
        return TicketEnd::Open;
    }
    if after.last_match.as_ref().is_some_and(|last| last.id == before.ticket_id && last.state != MatchState::Failed) {
        return TicketEnd::Accepted;
    }
    // The server answers a moment after its own deadline at the earliest.
    if after.server_time >= before.expires_at - 1_500.0 {
        TicketEnd::RanOut
    } else {
        TicketEnd::Closed
    }
}

fn whole(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value.as_u64().or_else(|| value.as_f64().filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0).map(|n| n as u64))
}

fn time(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|at| at.is_finite() && *at > 0.0)
}

fn id(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string)
}

fn parse_ticket(value: &Value) -> Option<Ticket> {
    Some(Ticket {
        ticket_id: id(value.get("ticketId"))?,
        state: TicketState::parse(value.get("state").and_then(Value::as_str).unwrap_or("")),
        table_id: id(value.get("tableId")),
        starts_at: time(value.get("startsAt")).unwrap_or(0.0),
        expires_at: time(value.get("expiresAt"))?,
        position: whole(value.get("position")).filter(|place| *place > 0).map(|place| place.min(u64::from(u32::MAX)) as u32),
        preferences: Terms::from_value(value.get("preferences").unwrap_or(&Value::Null)),
    })
}

fn parse_current_seat(value: &Value) -> Option<CurrentSeat> {
    let state = SeatState::parse(value.get("state").and_then(Value::as_str).unwrap_or(""));
    Some(CurrentSeat {
        table_id: id(value.get("tableId"))?,
        state,
        seat_index: whole(value.get("seatIndex")).filter(|_| state.funded()).map(|seat| seat.min(255) as u32),
        expires_at: time(value.get("expiresAt")).filter(|_| state.funded()),
    })
}

fn parse_last_match(value: &Value) -> Option<LastMatch> {
    Some(LastMatch {
        id: id(value.get("id"))?,
        table_id: id(value.get("tableId"))?,
        source_table_id: id(value.get("sourceTableId")),
        created_at: time(value.get("createdAt")).unwrap_or(0.0),
        state: MatchState::parse(value.get("state").and_then(Value::as_str).unwrap_or("")),
        seat_index: whole(value.get("seatIndex")).map(|seat| seat.min(255) as u32),
        buy_in: whole(value.get("buyIn")),
        code: id(value.get("code")),
        message: id(value.get("message")),
    })
}

/// Read a status answer (`data` of `GET /api/matchmaking` and of the
/// preference, queue and cancel calls). `None` when it is not one.
pub fn parse_status(value: &Value, received_at: f64) -> Option<Status> {
    let server_time = time(value.get("serverTime"))?;
    Some(Status {
        server_time,
        preferences: Terms::from_value(value.get("preferences")?),
        ticket: value.get("ticket").filter(|ticket| ticket.is_object()).and_then(parse_ticket),
        last_match: value.get("lastMatch").filter(|last| last.is_object()).and_then(parse_last_match),
        current_seat: value.get("currentSeat").filter(|seat| seat.is_object()).and_then(parse_current_seat),
        received_at,
    })
}

/// Read a funded seat receipt. `None` unless it says `seated` at a table.
pub fn parse_receipt(value: &Value) -> Option<Receipt> {
    if value.get("state").and_then(Value::as_str) != Some("seated") {
        return None;
    }
    Some(Receipt {
        id: id(value.get("id"))?,
        table_id: id(value.get("tableId"))?,
        seat_index: whole(value.get("seatIndex")).map(|seat| seat.min(255) as u32),
        buy_in: whole(value.get("buyIn")),
        created_at: time(value.get("createdAt")).unwrap_or(0.0),
        source_table_id: id(value.get("sourceTableId")),
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum MatchErrorKind {
    /// 400 `INVALID_MATCH_INPUT`; the field it names, if any.
    InvalidInput(Option<String>),
    /// 404 `NO_MATCH`: no compatible public cash table. Offer to queue.
    NoMatch,
    /// 409 `MATCH_CONFLICT`: the ticket or request is no longer what this
    /// page shows. Refresh; no automatic retry.
    Conflict,
    /// 409 `SEAT_HELD`: the seat is held for a waiting player.
    SeatHeld,
    /// 409 `QUEUE_FULL`.
    QueueFull,
    /// 409 `MATCH_PENDING`, a lost response, or a server error that says
    /// nothing definite. The seat may or may not be funded.
    Uncertain,
    /// 429; seconds to wait.
    RateLimited(Option<u64>),
    /// 503 `MAINTENANCE`.
    Maintenance,
    /// 503 `FINANCIAL_FREEZE`.
    FinancialFreeze,
    /// 403 `FEATURE_DISABLED`.
    FeatureDisabled,
    /// 409 `PLAYER_CAPACITY`.
    PlayerCapacity,
    /// The table or wallet refused the seat for good (for example not
    /// enough chips): nothing was reserved.
    Rejected(Option<String>),
    /// The session is over.
    SignedOut,
    /// This server has no matchmaking (404 without a matchmaking code).
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchError {
    pub kind: MatchErrorKind,
    /// One plain sentence for the player.
    pub message: String,
}

impl MatchError {
    /// The outcome of a funding request is not known.
    pub fn uncertain(&self) -> bool {
        self.kind == MatchErrorKind::Uncertain
    }
}

/// What kind of call was refused: funding calls treat silence as uncertain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Call {
    Read,
    /// Preferences, queue, cancel, consolidation: no chips move.
    Write,
    /// Quick Seat and Accept: chips are reserved.
    Funding,
}

fn wait_sentence(seconds: Option<u64>) -> String {
    match seconds {
        Some(1) => "Too many matchmaking requests. Try again in 1 second.".to_string(),
        Some(seconds) => format!("Too many matchmaking requests. Try again in {} seconds.", seconds),
        None => "Too many matchmaking requests. Wait a minute and try again.".to_string(),
    }
}

fn field_name(field: &str) -> &'static str {
    match field {
        "gameType" => "game",
        "bettingStructure" => "betting structure",
        "smallBlind" => "small blind",
        "bigBlind" => "big blind",
        "maxPlayers" => "number of seats",
        "buyIn" => "buy-in",
        "autoConsolidate" => "table moves setting",
        "startsAt" => "start time",
        "tableId" => "table",
        "ticketId" => "ticket",
        "idempotencyKey" => "request",
        _ => "request",
    }
}

/// Map a refusal to what the page does about it. `code` is `error.code`
/// (never a bare HTTP status), `status` the HTTP status when the server
/// answered at all, `server_message` its sentence (a fallback only).
pub fn classify(
    call: Call,
    code: Option<&str>,
    status: Option<u16>,
    field: Option<&str>,
    retry_after: Option<u64>,
    server_message: &str,
) -> MatchError {
    let make = |kind: MatchErrorKind, message: &str| MatchError { kind, message: message.to_string() };
    match (code, status) {
        (Some("INVALID_MATCH_INPUT"), _) => {
            let message = match field {
                Some("startsAt") => "Choose a start time between now and seven days from now.".to_string(),
                Some("buyIn") => "Check the blinds and the buy-in: whole chips, small blind up to big blind up to buy-in, at most 1,000,000.".to_string(),
                Some(field) if field != "body" => format!("The {} is not valid. Check it and try again.", field_name(field)),
                _ => "The request was not valid. Check the settings and try again.".to_string(),
            };
            MatchError { kind: MatchErrorKind::InvalidInput(field.filter(|f| *f != "body").map(str::to_string)), message }
        }
        (Some("NO_MATCH"), _) => make(
            MatchErrorKind::NoMatch,
            "No public cash table matches these settings right now. Nothing was taken from your wallet.",
        ),
        (Some("MATCH_CONFLICT"), _) => make(
            MatchErrorKind::Conflict,
            "Your matchmaking status changed. It has been read again; check it before trying once more.",
        ),
        (Some("SEAT_HELD"), _) => make(
            MatchErrorKind::SeatHeld,
            "The free seat is held for a player on the waitlist. Join the waitlist to get your turn.",
        ),
        (Some("QUEUE_FULL"), _) => make(MatchErrorKind::QueueFull, "The queue is full right now. Try again later."),
        (Some("MATCH_PENDING"), _) => make(
            MatchErrorKind::Uncertain,
            "The server has not confirmed the seat yet. Do not buy in again: check your tables and wallet first.",
        ),
        (Some("RATE_LIMIT_EXCEEDED"), _) | (_, Some(429)) => MatchError {
            kind: MatchErrorKind::RateLimited(retry_after),
            message: wait_sentence(retry_after),
        },
        (Some("MAINTENANCE"), _) => make(
            MatchErrorKind::Maintenance,
            "The service is under maintenance, so no seat can be funded now. Nothing was taken from your wallet.",
        ),
        (Some("FINANCIAL_FREEZE"), _) => make(
            MatchErrorKind::FinancialFreeze,
            "Chip movements are paused, so no seat can be funded now. Your balance is unchanged.",
        ),
        (Some("FEATURE_DISABLED"), _) => make(MatchErrorKind::FeatureDisabled, "This is switched off for your account right now."),
        (Some("PLAYER_CAPACITY"), _) => make(
            MatchErrorKind::PlayerCapacity,
            "The tables are at capacity. A seat can be funded when a seated player leaves.",
        ),
        (Some("MATCH_NOT_FOUND"), _) => make(MatchErrorKind::Unsupported, "This server does not offer that matchmaking action."),
        (_, Some(401)) => make(MatchErrorKind::SignedOut, "Your session has ended. Sign in again."),
        // A coded refusal relayed from the table or wallet: definite.
        (Some(other), Some(status)) if status < 500 => MatchError {
            kind: MatchErrorKind::Rejected(Some(other.to_string())),
            message: if server_message.trim().is_empty() {
                "The seat was refused. Nothing was taken from your wallet.".to_string()
            } else {
                format!("The seat was refused: {}. Nothing was taken from your wallet.", server_message.trim().trim_end_matches('.'))
            },
        },
        (None, Some(404)) => make(MatchErrorKind::Unsupported, "This server does not offer matchmaking."),
        (None, Some(status)) if status < 500 && call != Call::Funding => MatchError {
            kind: MatchErrorKind::Rejected(None),
            message: if server_message.trim().is_empty() { "The request was refused.".to_string() } else { server_message.trim().to_string() },
        },
        // Silence, a 5xx, or an uncoded refusal of a funding call.
        _ if call == Call::Funding => make(
            MatchErrorKind::Uncertain,
            "The answer did not arrive, so the seat may or may not be yours. Do not buy in again: check your tables and wallet first.",
        ),
        _ => make(MatchErrorKind::Uncertain, "The server could not be reached. Try again in a moment."),
    }
}

fn error_from(call: Call, error: &PokerError) -> MatchError {
    let text = match error {
        PokerError::GameError(message) | PokerError::AuthenticationError(message) => message.clone(),
        _ => String::new(),
    };
    let status = match error {
        PokerError::AuthenticationError(_) => api::error_status(error).or(Some(401)),
        _ => api::error_status(error),
    };
    // The api layer rewrites a 429 into its own sentence; the status says so.
    let status = if status.is_none() && api::is_rate_limited(error) { Some(429) } else { status };
    classify(
        call,
        api::error_code(error).as_deref(),
        status,
        api::error_field(error).as_deref(),
        api::retry_after_seconds(error),
        &text,
    )
}

// ---------------------------------------------------------------------------
// The unresolved attempt
// ---------------------------------------------------------------------------

/// One Quick Seat action: its key and the exact body that goes with it.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Attempt {
    pub key: String,
    /// The request body, byte for byte what every send of this attempt posts.
    pub body: Value,
    /// The buy-in the player confirmed.
    pub buy_in: u64,
    /// A send ended without a definite answer.
    pub uncertain: bool,
    /// The account the attempt belongs to.
    pub player_id: String,
}

/// Build the one request of a Quick Seat action. `overrides` are the
/// settings that differ from the saved preferences for this request only;
/// `buy_in` is the amount the player confirmed and is always sent, so the
/// amount reserved is the amount shown.
pub fn new_attempt(key: String, player_id: &str, terms: &Terms) -> Attempt {
    Attempt {
        body: json!({ "idempotencyKey": key, "preferences": terms.to_value() }),
        key,
        buy_in: terms.buy_in,
        uncertain: false,
        player_id: player_id.to_string(),
    }
}

/// Why a new funding action cannot start.
#[derive(Debug, Clone, PartialEq)]
pub enum Blocked {
    /// An earlier attempt of this browser has no definite answer yet.
    UnresolvedAttempt(Attempt),
    /// The server's last attempt for this player is pending or unknown.
    UnresolvedMatch(LastMatch),
}

/// Whether a NEW buy-in may start, given the kept attempt and status.
pub fn funding_block(attempt: Option<&Attempt>, status: Option<&Status>) -> Option<Blocked> {
    if let Some(attempt) = attempt.filter(|attempt| attempt.uncertain) {
        // The server may meanwhile have said how exactly this attempt ended.
        let settled = status
            .and_then(|status| status.last_match.as_ref())
            .is_some_and(|last| last.id == attempt.key && !last.state.uncertain());
        if !settled {
            return Some(Blocked::UnresolvedAttempt(attempt.clone()));
        }
    }
    status
        .and_then(|status| status.last_match.as_ref())
        .filter(|last| last.state.uncertain())
        .map(|last| Blocked::UnresolvedMatch(last.clone()))
}

thread_local! {
    static STATUS: RefCell<Option<Status>> = const { RefCell::new(None) };
    static ATTEMPT: RefCell<Option<Attempt>> = const { RefCell::new(None) };
    /// Seats this session saw funded by matchmaking, by table id.
    static FUNDED: RefCell<HashMap<String, Receipt>> = RefCell::new(HashMap::new());
    /// The latest live-seat answer per table id.
    static SEATS: RefCell<HashMap<String, SeatRead>> = RefCell::new(HashMap::new());
    static CONSENT: RefCell<Option<HashMap<String, bool>>> = const { RefCell::new(None) };
    /// The account the kept state belongs to.
    static OWNER: RefCell<String> = const { RefCell::new(String::new()) };
    /// False once the server answered that it has no matchmaking.
    static SUPPORTED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

fn announce() {
    api::notify(STATE_EVENT);
}

fn player_id() -> String {
    api::session_get::<Value>(api::USER_KEY)
        .and_then(|user| user.get("id").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default()
}

fn session_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok()?
}

fn store(key: &str, value: Option<&Value>) {
    if let Some(storage) = session_storage() {
        match value {
            Some(value) => {
                let _ = storage.set_item(key, &value.to_string());
            }
            None => {
                let _ = storage.remove_item(key);
            }
        }
    }
}

fn load(key: &str) -> Option<Value> {
    serde_json::from_str(&session_storage()?.get_item(key).ok()??).ok()
}

/// Everything kept belongs to one account: drop it when another signs in
/// (or nobody is signed in).
fn check_owner() {
    let current = player_id();
    let changed = OWNER.with(|owner| {
        let mut owner = owner.borrow_mut();
        if *owner == current {
            false
        } else {
            *owner = current.clone();
            true
        }
    });
    if !changed {
        return;
    }
    STATUS.with(|status| *status.borrow_mut() = None);
    FUNDED.with(|funded| funded.borrow_mut().clear());
    SEATS.with(|seats| seats.borrow_mut().clear());
    // What session storage holds may be another account's.
    let kept: Option<Attempt> = load(ATTEMPT_KEY).and_then(|value| serde_json::from_value(value).ok());
    let kept = kept.filter(|attempt| !current.is_empty() && attempt.player_id == current);
    if kept.is_none() {
        store(ATTEMPT_KEY, None);
    }
    ATTEMPT.with(|attempt| *attempt.borrow_mut() = kept);
    let consent = load(CONSENT_KEY)
        .filter(|value| !current.is_empty() && value.get("player").and_then(Value::as_str) == Some(current.as_str()))
        .and_then(|value| value.get("tables").and_then(Value::as_object).cloned())
        .map(|tables| tables.into_iter().filter_map(|(table, on)| Some((table, on.as_bool()?))).collect::<HashMap<_, _>>());
    if consent.is_none() {
        store(CONSENT_KEY, None);
    }
    CONSENT.with(|kept| *kept.borrow_mut() = consent);
}

fn keep_attempt(attempt: Option<Attempt>) {
    store(ATTEMPT_KEY, attempt.as_ref().and_then(|attempt| serde_json::to_value(attempt).ok()).as_ref());
    ATTEMPT.with(|kept| *kept.borrow_mut() = attempt);
}

fn note_consent(table_id: &str, enabled: bool) {
    let owner = player_id();
    CONSENT.with(|kept| {
        let mut kept = kept.borrow_mut();
        let tables = kept.get_or_insert_with(HashMap::new);
        tables.insert(table_id.to_string(), enabled);
        let map: Map<String, Value> = tables.iter().map(|(table, on)| (table.clone(), Value::Bool(*on))).collect();
        store(CONSENT_KEY, Some(&json!({ "player": owner, "tables": map })));
    });
}

fn note_receipt(receipt: &Receipt, auto_consolidate: Option<bool>) {
    FUNDED.with(|funded| funded.borrow_mut().insert(receipt.table_id.clone(), receipt.clone()));
    if let Some(enabled) = auto_consolidate {
        note_consent(&receipt.table_id, enabled);
    }
    table_known(&receipt.table_id);
}

fn table_known(table_id: &str) {
    crate::services::table_service::remember_table(table_id);
}

/// Keep a newer status; an answer older than the kept one (by the server's
/// clock) is dropped. Returns whether it was kept.
fn keep_status(status: Status) -> bool {
    let kept = STATUS.with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.as_ref().is_some_and(|known| known.server_time > status.server_time) {
            return false;
        }
        *kept = Some(status.clone());
        true
    });
    if !kept {
        return false;
    }
    if let Some(seat) = &status.current_seat {
        let read = SeatRead { seat: seat.clone(), server_time: status.server_time, received_at: status.received_at };
        let before = SEATS.with(|seats| seats.borrow_mut().insert(seat.table_id.clone(), read));
        if seat.state == SeatState::Absent {
            // Whatever receipt was kept for that table describes no seat now.
            let had_receipt = FUNDED.with(|funded| funded.borrow_mut().remove(&seat.table_id).is_some());
            drop_consent(&seat.table_id);
            // The stack went back (or never left): show the wallet as it is.
            if had_receipt || before.is_some_and(|before| before.seat.state.funded()) {
                api::notify(api::WALLET_EVENT);
            }
        }
    }
    if let Some(last) = &status.last_match {
        // `lastMatch` alone never makes a seat: the live seat must agree.
        if seat_verdict(last, status.current_seat.as_ref()) == SeatVerdict::Funded {
            let receipt = Receipt {
                id: last.id.clone(),
                table_id: last.table_id.clone(),
                seat_index: last.seat_index,
                buy_in: last.buy_in,
                created_at: last.created_at,
                source_table_id: last.source_table_id.clone(),
            };
            note_receipt(&receipt, None);
        }
        // The server knows how the kept attempt ended: it is resolved.
        let resolved = ATTEMPT.with(|attempt| {
            attempt.borrow().as_ref().is_some_and(|attempt| attempt.key == last.id && !last.state.uncertain())
        });
        if resolved {
            keep_attempt(None);
        }
    }
    announce();
    true
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// The last status read for the signed-in player, from memory.
pub fn status() -> Option<Status> {
    check_owner();
    STATUS.with(|status| status.borrow().clone())
}

/// False once the server said it has no matchmaking (an older backend).
pub fn supported() -> bool {
    SUPPORTED.with(std::cell::Cell::get)
}

/// The server's latest funding attempt for this player, from memory. The
/// table page reads it after a missed `table_moved` (then `refresh()`).
pub fn last_match() -> Option<LastMatch> {
    status()?.last_match
}

/// The Quick Seat attempt that has no definite answer yet, if any.
pub fn unresolved_attempt() -> Option<Attempt> {
    check_owner();
    ATTEMPT.with(|attempt| attempt.borrow().clone()).filter(|attempt| attempt.uncertain)
}

/// The receipt of the seat matchmaking funded at this table, if this
/// session knows one: from a Quick Seat or Accept answered here, or from
/// the server's `lastMatch` when `currentSeat` of the same answer confirms
/// it (awaiting arrival, seated or disconnected). A `currentSeat` that says
/// `absent` removes it. `Some` means the seat
/// is ALREADY FUNDED: the table page connects through the normal socket
/// flow and never shows or sends a buy-in for it.
pub fn funded_seat(table_id: &str) -> Option<Receipt> {
    check_owner();
    FUNDED.with(|funded| funded.borrow().get(table_id).cloned())
}

/// The live seat last read for this table, from memory (no request):
/// `None` until `read_seat(table_id)` or a `refresh()` whose latest match
/// destination is this table has answered. Follow `seat.state`:
/// awaiting arrival: open a NEW table socket; disconnected: reconnect;
/// seated with `seconds_left`: a REST-only seat with an idle deadline;
/// absent: refresh wallet and table, then OFFER a buy-in (never send one);
/// unknown: call `read_seat` again.
pub fn seat_at(table_id: &str) -> Option<SeatRead> {
    check_owner();
    SEATS.with(|seats| seats.borrow().get(table_id).cloned())
}

/// Ask the server for the player's live seat at one public cash table
/// (`GET /api/matchmaking?tableId=`, one read from the 60 per minute; it
/// also covers an ordinary join). The answer replaces `seat_at(table_id)`,
/// updates `funded_seat` and `consolidation` for that table and fires
/// `STATE_EVENT`. It only reads: it never funds a seat. `Err` leaves what
/// was known untouched (treat it like `unknown`).
pub async fn read_seat(table_id: &str) -> Result<SeatRead, MatchError> {
    check_owner();
    let path = format!("{}?tableId={}", BASE, js_sys::encode_uri_component(table_id));
    let result: Result<Value, PokerError> = api::get(&path, Auth::Bearer).await;
    let value = result.map_err(|error| error_from(Call::Read, &error))?;
    let now = js_sys::Date::now();
    let status = parse_status(&value, now);
    let read = status
        .as_ref()
        .and_then(|status| Some(SeatRead {
            seat: status.current_seat.clone().filter(|seat| seat.table_id == table_id)?,
            server_time: status.server_time,
            received_at: status.received_at,
        }))
        .ok_or_else(|| MatchError {
            kind: MatchErrorKind::Unsupported,
            message: "The server did not say whether you still have this seat.".to_string(),
        })?;
    if let Some(status) = status {
        keep_status(status);
    }
    if let Some(answer) = parse_consolidation(&value, table_id) {
        match answer {
            Some(enabled) if read.seat.state.funded() => note_consent(table_id, enabled),
            Some(_) => {}
            None => {
                drop_consent(table_id);
            }
        }
    }
    announce();
    // An older answer may have lost against a newer one already kept.
    Ok(seat_at(table_id).unwrap_or(read))
}

/// The table page calls this when the player has left the seat (or the
/// server says they are not seated): the receipt no longer describes a seat.
pub fn forget_funded_seat(table_id: &str) {
    let removed = FUNDED.with(|funded| funded.borrow_mut().remove(table_id).is_some());
    let consent = drop_consent(table_id);
    if removed || consent {
        announce();
    }
}

/// What `data.consolidation.enabled` of `GET /api/matchmaking?tableId=` says:
/// `Some(Some(bool))` an explicit choice for the player's seat there,
/// `Some(None)` no active public cash seat there for this player (`null`),
/// `None` when the answer carries no readable `consolidation` for this table.
pub fn parse_consolidation(data: &Value, table_id: &str) -> Option<Option<bool>> {
    let consent = data.get("consolidation")?.as_object()?;
    if consent.get("tableId").and_then(Value::as_str).is_some_and(|id| id != table_id) {
        return None;
    }
    match consent.get("enabled")? {
        Value::Bool(enabled) => Some(Some(*enabled)),
        Value::Null => Some(None),
        _ => None,
    }
}

fn drop_consent(table_id: &str) -> bool {
    let removed = CONSENT.with(|kept| kept.borrow_mut().as_mut().is_some_and(|tables| tables.remove(table_id).is_some()));
    if removed {
        let owner = player_id();
        CONSENT.with(|kept| {
            let map: Map<String, Value> = kept
                .borrow()
                .as_ref()
                .map(|tables| tables.iter().map(|(table, on)| (table.clone(), Value::Bool(*on))).collect())
                .unwrap_or_default();
            store(CONSENT_KEY, Some(&json!({ "player": owner, "tables": map })));
        });
    }
    removed
}

/// Ask the server whether the player's seat at `table_id` may be moved to a
/// busier table (`GET /api/matchmaking?tableId=`, one read from the 60 per
/// minute). `Ok(Some(bool))` is the stored choice for that seat, on any
/// device; `Ok(None)` means the player has no active public cash seat there.
/// The answer replaces what `consolidation(table_id)` returns and, when it
/// changed, `STATE_EVENT` is fired. The same answer also refreshes the kept
/// status (ticket, last match). It only reads: it never funds a seat. Call
/// it when the seat appears, on reconnect and on a `primo-matchmaking`
/// refresh; on `Err` the last known value stays.
pub async fn read_consolidation(table_id: &str) -> Result<Option<bool>, MatchError> {
    check_owner();
    let path = format!("{}?tableId={}", BASE, js_sys::encode_uri_component(table_id));
    let result: Result<Value, PokerError> = api::get(&path, Auth::Bearer).await;
    let value = result.map_err(|error| error_from(Call::Read, &error))?;
    if let Some(status) = parse_status(&value, js_sys::Date::now()) {
        if keep_status(status) {
            announce();
        }
    }
    let Some(answer) = parse_consolidation(&value, table_id) else {
        return Err(MatchError {
            kind: MatchErrorKind::Unsupported,
            message: "The server did not say whether this seat may be moved.".to_string(),
        });
    };
    let before = consolidation(table_id);
    match answer {
        Some(enabled) => note_consent(table_id, enabled),
        None => {
            drop_consent(table_id);
        }
    }
    if before != answer {
        announce();
    }
    Ok(answer)
}

/// Whether the player allowed this seat to be moved to a busier table:
/// `Some(true | false)` is an explicit value (the server's, once
/// `read_consolidation` has run; before that the setting the seat was funded
/// with or the last `set_consolidation` answer in this session). `None`:
/// not known yet, or the player has no seat there.
pub fn consolidation(table_id: &str) -> Option<bool> {
    check_owner();
    CONSENT.with(|kept| kept.borrow().as_ref().and_then(|tables| tables.get(table_id).copied()))
}

async fn read_status(call: Call, path: &str, body: Option<&Value>) -> Result<Status, MatchError> {
    check_owner();
    let result: Result<Value, PokerError> = match body {
        Some(body) => api::post(path, body, Auth::Bearer).await,
        None => api::get(path, Auth::Bearer).await,
    };
    match result {
        Ok(value) => {
            SUPPORTED.with(|flag| flag.set(true));
            let status = parse_status(&value, js_sys::Date::now()).ok_or_else(|| MatchError {
                kind: MatchErrorKind::Uncertain,
                message: "The server's answer could not be read. Try again in a moment.".to_string(),
            })?;
            keep_status(status.clone());
            // An older answer may have lost against a newer one already kept.
            Ok(STATUS.with(|kept| kept.borrow().clone()).unwrap_or(status))
        }
        Err(error) => {
            let error = error_from(call, &error);
            if error.kind == MatchErrorKind::Unsupported && body.is_none() {
                SUPPORTED.with(|flag| flag.set(false));
            }
            Err(error)
        }
    }
}

/// `GET /api/matchmaking`. Call on sign-in, reconnection, return from the
/// background, on `CHANGED_EVENT`, and periodically while a ticket waits.
/// It only reads: it never funds a seat.
pub async fn refresh() -> Result<Status, MatchError> {
    read_status(Call::Read, BASE, None).await
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Save the settings as the player's defaults.
pub async fn save_preferences(terms: &Terms) -> Result<Status, MatchError> {
    read_status(Call::Write, &format!("{}/preferences", BASE), Some(&terms.to_value())).await
}

/// The body of a queue request. `table_id` makes it that table's waitlist;
/// there the table supplies the rules and blinds, so only the buy-in (and
/// the consent setting) go along. `starts_at` (Unix ms) schedules it.
pub fn queue_body(table_id: Option<&str>, starts_at: Option<f64>, terms: &Terms) -> Value {
    let mut body = Map::new();
    if let Some(table_id) = table_id {
        body.insert("tableId".to_string(), json!(table_id));
        body.insert("preferences".to_string(), json!({ "buyIn": terms.buy_in, "autoConsolidate": terms.auto_consolidate }));
    } else {
        body.insert("preferences".to_string(), terms.to_value());
    }
    if let Some(starts_at) = starts_at.filter(|at| at.is_finite() && *at > 0.0) {
        body.insert("startsAt".to_string(), json!(starts_at.round() as i64));
    }
    Value::Object(body)
}

/// Join a table's waitlist, register general interest, or schedule a
/// request. No chips move; an offer has to be accepted separately.
pub async fn queue(table_id: Option<&str>, starts_at: Option<f64>, terms: &Terms) -> Result<Status, MatchError> {
    let body = queue_body(table_id, starts_at, terms);
    let result = read_status(Call::Write, &format!("{}/queue", BASE), Some(&body)).await;
    if matches!(&result, Err(error) if error.kind == MatchErrorKind::Conflict) {
        let _ = refresh().await;
    }
    result
}

/// Remove the ticket. Releases a held seat without moving chips.
pub async fn cancel(ticket_id: &str) -> Result<Status, MatchError> {
    let result = read_status(Call::Write, &format!("{}/cancel", BASE), Some(&json!({ "ticketId": ticket_id }))).await;
    if matches!(&result, Err(error) if error.kind == MatchErrorKind::Conflict) {
        let _ = refresh().await;
    }
    result
}

/// Start a Quick Seat action for the amount the player has just confirmed.
/// Refused while an earlier funding attempt is unresolved: resolve that one
/// (`refresh()`, or `quick_seat` with the SAME attempt) instead.
/// Said when a cash join made outside matchmaking has no definite result.
pub const JOIN_UNRESOLVED_TEXT: &str = "A buy-in or a leave at a table has no confirmed result yet. Until the server's record of it is clear, Quick Seat and accepting a seat are off, so that no chips are counted twice. Nothing was sent. You can still check the status.";

/// A buy-in made through the ordinary table join (not matchmaking) that
/// has no definite result and stands in the way of a matchmaking buy-in:
/// for Accept the held seat's table (`Some`), for Quick Seat any table
/// (`None`: the server picks the table, so it could be that one).
/// Returns that table's id. The page must not send Quick Seat or Accept
/// while this is `Some`; `quick_seat` and `accept` refuse as well.
pub fn join_in_the_way(table_id: Option<&str>) -> Option<String> {
    use crate::services::seat_reconcile;
    let unresolved: Vec<String> = seat_reconcile::all_unresolved().into_iter().map(|pending| pending.table_id).collect();
    ordinary_hold(&unresolved, table_id)
}

/// The decision of `join_in_the_way`, from the tables that have an
/// unresolved ordinary join OR leave (pure). An unresolved leave counts
/// like a join: until it is settled the seat may still be ours, and a
/// matchmaking buy-in landing there would count chips twice.
pub fn ordinary_hold(unresolved_tables: &[String], table_id: Option<&str>) -> Option<String> {
    match table_id {
        Some(table_id) => unresolved_tables.iter().find(|table| table.as_str() == table_id).cloned(),
        // Quick Seat: the server picks the table, so any of them counts.
        None => unresolved_tables.first().cloned(),
    }
}

/// What `quick_seat` does with one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickSeatGate {
    Send,
    /// Not sent; the attempt was never sent before, so it is dropped.
    RefuseUnsent,
    /// Not sent; the attempt may have reached the server earlier: its key
    /// and body are KEPT so the same request can be sent again once the
    /// hold is gone. Until then only the read-only status check is left.
    RefuseKeep,
}

/// A retry is the same request with the same key, but if its first send
/// never arrived it would fund a NEW seat: it is held back like a first
/// send while an ordinary join or leave is unresolved.
pub fn quick_seat_gate(attempt_uncertain: bool, ordinary_hold: bool) -> QuickSeatGate {
    match (ordinary_hold, attempt_uncertain) {
        (false, _) => QuickSeatGate::Send,
        (true, false) => QuickSeatGate::RefuseUnsent,
        (true, true) => QuickSeatGate::RefuseKeep,
    }
}

fn join_refusal() -> MatchError {
    MatchError { kind: MatchErrorKind::Conflict, message: JOIN_UNRESOLVED_TEXT.to_string() }
}

pub fn begin_quick_seat(terms: &Terms) -> Result<Attempt, Blocked> {
    check_owner();
    let kept = ATTEMPT.with(|attempt| attempt.borrow().clone());
    if let Some(blocked) = funding_block(kept.as_ref(), status().as_ref()) {
        return Err(blocked);
    }
    let key = uuid::Uuid::new_v4().to_string();
    let attempt = new_attempt(key, &player_id(), terms);
    // Kept before the first send: a reload in mid-flight finds it.
    keep_attempt(Some(attempt.clone()));
    Ok(attempt)
}

/// Drop an attempt that was never sent (the player closed the dialog).
pub fn abandon_unsent(attempt: &Attempt) {
    let same = ATTEMPT.with(|kept| kept.borrow().as_ref().is_some_and(|kept| kept.key == attempt.key && !kept.uncertain));
    if same {
        keep_attempt(None);
    }
}

async fn fund(path: &str, body: &Value, auto_consolidate: Option<bool>) -> Result<Receipt, MatchError> {
    let result: Result<Value, PokerError> = api::post(path, body, Auth::Bearer).await;
    match result {
        Ok(value) => match parse_receipt(&value) {
            Some(receipt) => {
                // An earlier "absent" for this table is out of date now; the
                // status read that follows says what the table reports.
                SEATS.with(|seats| seats.borrow_mut().remove(&receipt.table_id));
                note_receipt(&receipt, auto_consolidate);
                api::notify(api::WALLET_EVENT);
                announce();
                Ok(receipt)
            }
            // A success that is not a seated receipt says nothing definite.
            None => Err(classify(Call::Funding, None, None, None, None, "")),
        },
        Err(error) => Err(error_from(Call::Funding, &error)),
    }
}

/// Send (or send again) one Quick Seat attempt: always the same key and
/// body. On an uncertain result the attempt stays, marked unresolved; on
/// any definite answer it is dropped. The page then opens the returned
/// table through the normal flow, without a buy-in.
pub async fn quick_seat(attempt: &Attempt) -> Result<Receipt, MatchError> {
    check_owner();
    // Neither a first send nor a re-send goes out beside an unresolved
    // ordinary join or leave (the server could seat us at that very table).
    match quick_seat_gate(attempt.uncertain, join_in_the_way(None).is_some()) {
        QuickSeatGate::Send => {}
        QuickSeatGate::RefuseUnsent => {
            keep_attempt(None);
            announce();
            return Err(join_refusal());
        }
        // The kept attempt (key, body, unresolved mark) stays exactly as it is.
        QuickSeatGate::RefuseKeep => return Err(join_refusal()),
    }
    // Whatever happens to this send, a reload must find the attempt unresolved.
    keep_attempt(Some(Attempt { uncertain: true, ..attempt.clone() }));
    let consent = attempt.body.get("preferences").and_then(|p| p.get("autoConsolidate")).and_then(Value::as_bool);
    let result = fund(&format!("{}/quick-seat", BASE), &attempt.body, consent).await;
    match &result {
        Err(error) if error.uncertain() => {
            // The wallet may have changed; the status says what the server knows.
            api::notify(api::WALLET_EVENT);
            let _ = refresh().await;
        }
        Err(error) => {
            keep_attempt(None);
            // The seat or the opponent may have gone during admission: the
            // player sees current state before deciding to try again.
            if matches!(error.kind, MatchErrorKind::Conflict | MatchErrorKind::NoMatch | MatchErrorKind::SeatHeld) {
                let _ = refresh().await;
            }
        }
        Ok(_) => {
            keep_attempt(None);
            let _ = refresh().await;
        }
    }
    announce();
    result
}

/// Accept the offered seat: funds it once. The ticket id is the key, so a
/// retry of the same ticket can never fund twice.
pub async fn accept(ticket: &Ticket) -> Result<Receipt, MatchError> {
    check_owner();
    if join_in_the_way(ticket.table_id.as_deref()).is_some() {
        return Err(join_refusal());
    }
    let body = json!({ "ticketId": ticket.ticket_id });
    let result = fund(&format!("{}/accept", BASE), &body, Some(ticket.preferences.auto_consolidate)).await;
    if let Err(error) = &result {
        if error.uncertain() {
            api::notify(api::WALLET_EVENT);
        }
    }
    let _ = refresh().await;
    result
}

/// Change the consent of the player's current funded seat at `table_id`.
/// Answers what the server stored.
pub async fn set_consolidation(table_id: &str, enabled: bool) -> Result<bool, MatchError> {
    check_owner();
    let body = json!({ "tableId": table_id, "enabled": enabled });
    let result: Result<Value, PokerError> = api::post(&format!("{}/consolidation", BASE), &body, Auth::Bearer).await;
    match result {
        Ok(value) => {
            let stored = value.get("enabled").and_then(Value::as_bool).unwrap_or(enabled);
            note_consent(table_id, stored);
            announce();
            Ok(stored)
        }
        Err(error) => {
            let mut error = error_from(Call::Write, &error);
            // Here the two codes mean something narrower than elsewhere.
            match error.kind {
                MatchErrorKind::NoMatch => {
                    error.message = "Table moves can only be set at a public cash table.".to_string();
                }
                MatchErrorKind::Conflict => {
                    error.message = "You have no funded seat at this table right now, so there is nothing to set.".to_string();
                }
                _ => {}
            }
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Words
// ---------------------------------------------------------------------------

/// "No-limit Texas Hold'em, blinds 1/2, 6 seats".
pub fn describe(terms: &Terms) -> String {
    let game = match terms.game_type.as_str() {
        "omaha" => "Omaha",
        _ => "Texas Hold'em",
    };
    let betting = match terms.betting_structure.as_str() {
        "pot_limit" => "Pot-limit",
        _ => "No-limit",
    };
    format!("{} {}, blinds {}/{}, {} seats", betting, game, terms.small_blind, terms.big_blind, terms.max_players)
}

/// "1:05" for a countdown of whole seconds.
pub fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_value() -> Value {
        json!({
            "preferences": {"gameType":"texas_holdem","bettingStructure":"no_limit","smallBlind":1,"bigBlind":2,"maxPlayers":6,"buyIn":100,"autoConsolidate":false},
            "ticket": {
                "ticketId":"4853532d-3527-4fc1-97bf-da7024bfba77","state":"waiting","tableId":null,
                "startsAt":1798641453989u64,"expiresAt":1798643253989u64,"position":1,
                "preferences":{"gameType":"omaha","bettingStructure":"pot_limit","smallBlind":7,"bigBlind":13,"maxPlayers":3,"buyIn":777,"autoConsolidate":true}
            },
            "lastMatch": null,
            "serverTime": 1798641453989u64
        })
    }

    #[test]
    fn seat_consent_is_read_as_three_answers() {
        let table = "0f5aa84a-9cf5-4c79-8416-cb248783cb55";
        let with = |enabled: Value| json!({"consolidation": {"tableId": table, "enabled": enabled}, "serverTime": 1});
        assert_eq!(parse_consolidation(&with(json!(true)), table), Some(Some(true)));
        assert_eq!(parse_consolidation(&with(json!(false)), table), Some(Some(false)));
        // null: no active public cash seat there for this player.
        assert_eq!(parse_consolidation(&with(Value::Null), table), Some(None));
        // Absent (no query was sent), malformed, or about another table: no answer.
        assert_eq!(parse_consolidation(&status_value(), table), None);
        assert_eq!(parse_consolidation(&with(json!("yes")), table), None);
        assert_eq!(parse_consolidation(&json!({"consolidation": {"tableId": table}}), table), None);
        assert_eq!(parse_consolidation(&json!({"consolidation": true}), table), None);
        assert_eq!(parse_consolidation(&with(json!(true)), "another-table"), None);
        // A row without the id is taken as the answer to the question asked.
        assert_eq!(parse_consolidation(&json!({"consolidation": {"enabled": true}}), table), Some(Some(true)));
    }

    #[test]
    fn the_end_of_a_ticket_is_told_apart() {
        let before = parse_status(&status_value(), 0.0).unwrap();
        let ticket = before.ticket.clone().unwrap();
        assert_eq!(ticket_end(&ticket, &before), TicketEnd::Open);
        let later = |server_time: f64, last: Value| {
            let mut value = status_value();
            value["ticket"] = Value::Null;
            value["serverTime"] = json!(server_time);
            value["lastMatch"] = last;
            parse_status(&value, 0.0).unwrap()
        };
        // Gone before its time: cancelled or declined somewhere.
        assert_eq!(ticket_end(&ticket, &later(ticket.expires_at - 60_000.0, Value::Null)), TicketEnd::Closed);
        // Gone at its deadline: it ran out.
        assert_eq!(ticket_end(&ticket, &later(ticket.expires_at + 200.0, Value::Null)), TicketEnd::RanOut);
        assert_eq!(ticket_end(&ticket, &later(ticket.expires_at - 1_000.0, Value::Null)), TicketEnd::RanOut);
        // Accepted on another device: the last match carries the ticket's id.
        let seated = json!({"id": ticket.ticket_id, "tableId": "t1", "sourceTableId": null, "createdAt": 1798641460000u64, "state": "seated", "seatIndex": 1, "buyIn": 777});
        assert_eq!(ticket_end(&ticket, &later(ticket.expires_at - 60_000.0, seated)), TicketEnd::Accepted);
        let failed = json!({"id": ticket.ticket_id, "tableId": "t1", "sourceTableId": null, "createdAt": 1798641460000u64, "state": "failed", "status": 409, "code": "MATCH_CONFLICT", "message": "x"});
        assert_eq!(ticket_end(&ticket, &later(ticket.expires_at - 60_000.0, failed)), TicketEnd::Closed);
        // Another request replaced it.
        let mut other = status_value();
        other["ticket"]["ticketId"] = json!("11111111-3527-4fc1-97bf-da7024bfba77");
        assert_eq!(ticket_end(&ticket, &parse_status(&other, 0.0).unwrap()), TicketEnd::Closed);
    }

    #[test]
    fn status_is_read_as_the_server_sends_it() {
        let status = parse_status(&status_value(), 5_000.0).unwrap();
        assert_eq!(status.server_time, 1798641453989.0);
        assert_eq!(status.preferences, Terms::default());
        let ticket = status.ticket.unwrap();
        assert_eq!(ticket.state, TicketState::Waiting);
        assert_eq!(ticket.table_id, None);
        assert_eq!(ticket.position, Some(1));
        assert_eq!(ticket.expires_at - ticket.starts_at, 30.0 * 60_000.0);
        assert_eq!(ticket.preferences.game_type, "omaha");
        assert_eq!(ticket.preferences.buy_in, 777);
        assert!(ticket.preferences.auto_consolidate);
        assert!(status.last_match.is_none());
    }

    #[test]
    fn a_status_without_server_time_or_preferences_is_not_one() {
        assert!(parse_status(&json!({"preferences": {}}), 0.0).is_none());
        assert!(parse_status(&json!({"serverTime": 5}), 0.0).is_none());
        assert!(parse_status(&json!({"tableId": "x", "enabled": true}), 0.0).is_none());
    }

    #[test]
    fn ticket_states() {
        let mut value = status_value();
        for (text, state, position) in [
            ("scheduled", TicketState::Scheduled, Value::Null),
            ("waiting", TicketState::Waiting, json!(3)),
            ("offered", TicketState::Offered, Value::Null),
            ("later", TicketState::Other("later".to_string()), Value::Null),
        ] {
            value["ticket"]["state"] = json!(text);
            value["ticket"]["position"] = position.clone();
            let ticket = parse_status(&value, 0.0).unwrap().ticket.unwrap();
            assert_eq!(ticket.state, state);
            assert_eq!(ticket.position, position.as_u64().map(|p| p as u32));
        }
        // A ticket without an id or expiry cannot be shown or acted on.
        value["ticket"]["ticketId"] = Value::Null;
        assert!(parse_status(&value, 0.0).unwrap().ticket.is_none());
    }

    #[test]
    fn an_unresolved_ordinary_join_or_leave_holds_matchmaking_buy_ins() {
        let none: Vec<String> = Vec::new();
        // The list holds joins AND leaves alike: a table is enough.
        let some = vec!["t-leave".to_string(), "t-join".to_string()];
        assert_eq!(ordinary_hold(&none, None), None);
        assert_eq!(ordinary_hold(&none, Some("t-join")), None);
        // Quick Seat (no table known): any unresolved table holds it.
        assert_eq!(ordinary_hold(&some, None).as_deref(), Some("t-leave"));
        assert_eq!(ordinary_hold(&some[..1], None).as_deref(), Some("t-leave"));
        // Accept: only that table.
        assert_eq!(ordinary_hold(&some, Some("t-join")).as_deref(), Some("t-join"));
        assert_eq!(ordinary_hold(&some, Some("elsewhere")), None);
        // No hold: both a first send and a retry go out.
        assert_eq!(quick_seat_gate(false, false), QuickSeatGate::Send);
        assert_eq!(quick_seat_gate(true, false), QuickSeatGate::Send);
        // Hold: a first send is dropped unsent; a retry is refused too but
        // its key is kept.
        assert_eq!(quick_seat_gate(false, true), QuickSeatGate::RefuseUnsent);
        assert_eq!(quick_seat_gate(true, true), QuickSeatGate::RefuseKeep);
        assert!(JOIN_UNRESOLVED_TEXT.contains("buy-in or a leave") && !JOIN_UNRESOLVED_TEXT.contains('$'));
    }

    #[test]
    fn current_seat_is_read_and_decides_over_last_match() {
        let mut value = status_value();
        assert!(parse_status(&value, 0.0).unwrap().current_seat.is_none());
        value["currentSeat"] = Value::Null;
        assert!(parse_status(&value, 0.0).unwrap().current_seat.is_none());
        value["lastMatch"] = json!({"id":"k","tableId":"t","createdAt":10,"state":"seated","seatIndex":1,"buyIn":200});
        let last = parse_status(&value, 0.0).unwrap().last_match.unwrap();
        // The receipt alone confirms nothing.
        assert_eq!(seat_verdict(&last, None), SeatVerdict::Unconfirmed);
        for (state, verdict) in [
            ("awaiting_arrival", SeatVerdict::Funded),
            ("seated", SeatVerdict::Funded),
            ("disconnected", SeatVerdict::Funded),
            ("absent", SeatVerdict::Released),
            ("unknown", SeatVerdict::Unconfirmed),
            ("something_new", SeatVerdict::Unconfirmed),
        ] {
            value["currentSeat"] = json!({"tableId":"t","state":state,"seatIndex":1,"expiresAt":5000});
            let status = parse_status(&value, 0.0).unwrap();
            let seat = status.current_seat.clone().unwrap();
            assert_eq!(seat_verdict(&last, Some(&seat)), verdict, "{}", state);
            // Seat and deadline only mean something for a funded seat.
            assert_eq!(seat.seat_index.is_some(), seat.state.funded());
            assert_eq!(seat.expires_at.is_some(), seat.state.funded());
        }
        // A live seat at ANOTHER table says nothing about this receipt.
        value["currentSeat"] = json!({"tableId":"other","state":"absent","seatIndex":null,"expiresAt":null});
        let seat = parse_status(&value, 0.0).unwrap().current_seat.unwrap();
        assert_eq!(seat_verdict(&last, Some(&seat)), SeatVerdict::Unconfirmed);
        assert_eq!((seat.state, seat.seat_index, seat.expires_at), (SeatState::Absent, None, None));
        // A failed receipt is never a seat.
        value["lastMatch"]["state"] = json!("failed");
        let failed = parse_status(&value, 0.0).unwrap().last_match.unwrap();
        let live = CurrentSeat { table_id: "t".into(), state: SeatState::Seated, seat_index: Some(0), expires_at: None };
        assert_eq!(seat_verdict(&failed, Some(&live)), SeatVerdict::Unconfirmed);
    }

    #[test]
    fn seat_deadline_counts_on_the_server_clock() {
        let seat = CurrentSeat { table_id: "t".into(), state: SeatState::Seated, seat_index: Some(0), expires_at: Some(1_120_000.0) };
        // The browser clock is an hour ahead of the server's.
        let read = SeatRead { seat: seat.clone(), server_time: 1_000_000.0, received_at: 4_600_000.0 };
        assert_eq!(read.seconds_left(4_600_000.0), Some(120));
        assert_eq!(read.seconds_left(4_630_500.0), Some(90));
        assert_eq!(read.seconds_left(4_900_000.0), Some(0));
        // A clock that went backwards counts as no time passed.
        assert_eq!(read.seconds_left(4_000_000.0), Some(120));
        let connected = SeatRead { seat: CurrentSeat { expires_at: None, ..seat }, server_time: 1.0, received_at: 1.0 };
        assert_eq!(connected.seconds_left(5.0), None);
    }

    #[test]
    fn last_match_states() {
        let mut value = status_value();
        value["lastMatch"] = json!({"id":"k","tableId":"t","sourceTableId":null,"createdAt":10,"state":"pending"});
        let last = parse_status(&value, 0.0).unwrap().last_match.unwrap();
        assert_eq!(last.state, MatchState::Pending);
        assert!(last.state.uncertain());
        assert_eq!(last.source_table_id, None);
        value["lastMatch"]["state"] = json!("unknown");
        assert!(parse_status(&value, 0.0).unwrap().last_match.unwrap().state.uncertain());
        value["lastMatch"] = json!({"id":"k","tableId":"t","sourceTableId":"s","createdAt":10,"state":"seated","seatIndex":0,"buyIn":200});
        let last = parse_status(&value, 0.0).unwrap().last_match.unwrap();
        assert_eq!((last.state.clone(), last.seat_index, last.buy_in), (MatchState::Seated, Some(0), Some(200)));
        assert_eq!(last.source_table_id.as_deref(), Some("s"));
        assert!(!last.state.uncertain());
        value["lastMatch"] = json!({"id":"k","tableId":"t","createdAt":10,"state":"failed","status":400,"code":"INSUFFICIENT_FUNDS","message":"Insufficient funds"});
        let last = parse_status(&value, 0.0).unwrap().last_match.unwrap();
        assert_eq!(last.state, MatchState::Failed);
        assert_eq!(last.code.as_deref(), Some("INSUFFICIENT_FUNDS"));
        value["lastMatch"]["state"] = json!("cancelled");
        assert_eq!(parse_status(&value, 0.0).unwrap().last_match.unwrap().state, MatchState::Cancelled);
    }

    #[test]
    fn receipt_needs_a_seated_state() {
        let receipt = parse_receipt(&json!({"id":"k","tableId":"t","sourceTableId":null,"createdAt":5,"state":"seated","seatIndex":2,"buyIn":100})).unwrap();
        assert_eq!((receipt.table_id.as_str(), receipt.seat_index, receipt.buy_in), ("t", Some(2), Some(100)));
        assert!(parse_receipt(&json!({"id":"k","tableId":"t","state":"pending"})).is_none());
        assert!(parse_receipt(&status_value()).is_none());
    }

    #[test]
    fn countdown_runs_on_the_servers_clock() {
        // The browser clock is an hour ahead of the server: it must not matter.
        let server = 1_000_000.0;
        let browser = server + 3_600_000.0;
        let mut value = status_value();
        value["serverTime"] = json!(server);
        value["ticket"]["state"] = json!("offered");
        value["ticket"]["expiresAt"] = json!(server + 60_000.0);
        let status = parse_status(&value, browser).unwrap();
        assert_eq!(status.seconds_until(server + 60_000.0, browser), 60);
        assert_eq!(status.seconds_until(server + 60_000.0, browser + 1.0), 60);
        assert_eq!(status.seconds_until(server + 60_000.0, browser + 1_000.0), 59);
        assert_eq!(status.seconds_until(server + 60_000.0, browser + 59_999.0), 1);
        assert_eq!(status.seconds_until(server + 60_000.0, browser + 60_000.0), 0);
        assert_eq!(status.seconds_until(server + 60_000.0, browser + 90_000.0), 0);
        // A browser clock that jumped back counts as no time passed.
        assert_eq!(status.seconds_until(server + 60_000.0, browser - 5_000.0), 60);
        assert!(status.live_ticket(browser + 59_000.0).is_some());
        assert!(status.live_ticket(browser + 60_000.0).is_none());
        assert_eq!(clock(60), "1:00");
        assert_eq!(clock(9), "0:09");
        assert_eq!(clock(1799), "29:59");
    }

    #[test]
    fn an_attempt_keeps_one_key_and_one_body() {
        let terms = Terms { buy_in: 200, ..Terms::default() };
        let attempt = new_attempt("11111111-1111-4111-8111-111111111111".to_string(), "p", &terms);
        assert_eq!(attempt.body["idempotencyKey"], json!("11111111-1111-4111-8111-111111111111"));
        assert_eq!(attempt.body["preferences"]["buyIn"], json!(200));
        assert_eq!(attempt.buy_in, 200);
        // What goes to storage and comes back is the same request.
        let stored = serde_json::to_value(&attempt).unwrap();
        let back: Attempt = serde_json::from_value(stored).unwrap();
        assert_eq!(back, attempt);
        assert_eq!(back.body.to_string(), attempt.body.to_string());
        let retry = Attempt { uncertain: true, ..back };
        assert_eq!(retry.key, attempt.key);
        assert_eq!(retry.body, attempt.body);
    }

    #[test]
    fn no_new_buy_in_while_a_result_is_uncertain() {
        let terms = Terms::default();
        let fresh = new_attempt("a".to_string(), "p", &terms);
        let unresolved = Attempt { uncertain: true, ..fresh.clone() };
        // An attempt that was never sent does not block.
        assert_eq!(funding_block(Some(&fresh), None), None);
        assert_eq!(funding_block(Some(&unresolved), None), Some(Blocked::UnresolvedAttempt(unresolved.clone())));
        let mut value = status_value();
        value["lastMatch"] = json!({"id":"a","tableId":"t","createdAt":10,"state":"pending"});
        let pending = parse_status(&value, 0.0).unwrap();
        assert!(matches!(funding_block(Some(&unresolved), Some(&pending)), Some(Blocked::UnresolvedAttempt(_))));
        // Another browser's attempt, still pending on the server, blocks too.
        assert!(matches!(funding_block(None, Some(&pending)), Some(Blocked::UnresolvedMatch(_))));
        value["lastMatch"]["state"] = json!("unknown");
        assert!(matches!(funding_block(None, Some(&parse_status(&value, 0.0).unwrap())), Some(Blocked::UnresolvedMatch(_))));
        // The server says how the attempt ended: free again.
        for state in ["seated", "failed", "cancelled"] {
            value["lastMatch"]["state"] = json!(state);
            assert_eq!(funding_block(Some(&unresolved), Some(&parse_status(&value, 0.0).unwrap())), None, "{}", state);
        }
        // A settled result of a DIFFERENT attempt does not resolve this one.
        value["lastMatch"]["id"] = json!("other");
        assert!(matches!(funding_block(Some(&unresolved), Some(&parse_status(&value, 0.0).unwrap())), Some(Blocked::UnresolvedAttempt(_))));
    }

    #[test]
    fn queue_bodies() {
        let terms = Terms { buy_in: 150, auto_consolidate: true, ..Terms::default() };
        let general = queue_body(None, None, &terms);
        assert_eq!(general, json!({"preferences": terms.to_value()}));
        let table = queue_body(Some("t1"), None, &terms);
        assert_eq!(table, json!({"tableId":"t1","preferences":{"buyIn":150,"autoConsolidate":true}}));
        let scheduled = queue_body(None, Some(1798645056386.4), &terms);
        assert_eq!(scheduled["startsAt"], json!(1798645056386i64));
        assert!(scheduled["startsAt"].is_i64());
        assert!(queue_body(None, Some(f64::NAN), &terms).get("startsAt").is_none());
    }

    #[test]
    fn local_checks_of_the_settings() {
        assert_eq!(Terms::default().problem(), None);
        let bad = |change: fn(&mut Terms)| {
            let mut terms = Terms::default();
            change(&mut terms);
            terms.problem().map(|(field, _)| field)
        };
        assert_eq!(bad(|t| t.small_blind = 0), Some("smallBlind"));
        assert_eq!(bad(|t| t.big_blind = 0), Some("bigBlind"));
        assert_eq!(bad(|t| { t.small_blind = 5; t.big_blind = 4 }), Some("bigBlind"));
        assert_eq!(bad(|t| t.buy_in = 1), Some("buyIn"));
        assert_eq!(bad(|t| t.buy_in = 1_000_001), Some("buyIn"));
        assert_eq!(bad(|t| t.max_players = 1), Some("maxPlayers"));
        assert_eq!(bad(|t| t.max_players = 11), Some("maxPlayers"));
        assert_eq!(bad(|t| t.game_type = "stud".to_string()), Some("gameType"));
        assert_eq!(bad(|t| t.betting_structure = "fixed".to_string()), Some("bettingStructure"));
        assert_eq!(bad(|t| { t.small_blind = 2; t.big_blind = 2; t.buy_in = 2; t.max_players = 10 }), None);
        assert_eq!(bad(|t| t.buy_in = 1_000_000), None);
    }

    #[test]
    fn every_error_of_the_guide_maps_to_its_action() {
        use MatchErrorKind::*;
        let kind = |call, code: Option<&str>, status, field: Option<&str>| classify(call, code, status, field, Some(17), "Words").kind;
        assert_eq!(kind(Call::Write, Some("INVALID_MATCH_INPUT"), Some(400), Some("startsAt")), InvalidInput(Some("startsAt".to_string())));
        assert_eq!(kind(Call::Write, Some("INVALID_MATCH_INPUT"), Some(400), Some("body")), InvalidInput(None));
        assert_eq!(kind(Call::Read, Some("INVALID_MATCH_INPUT"), Some(400), None), InvalidInput(None));
        assert_eq!(kind(Call::Funding, Some("NO_MATCH"), Some(404), None), NoMatch);
        assert_eq!(kind(Call::Write, Some("MATCH_CONFLICT"), Some(409), None), Conflict);
        assert_eq!(kind(Call::Funding, Some("SEAT_HELD"), Some(409), None), SeatHeld);
        assert_eq!(kind(Call::Write, Some("QUEUE_FULL"), Some(409), None), QueueFull);
        assert_eq!(kind(Call::Funding, Some("MATCH_PENDING"), Some(409), None), Uncertain);
        assert_eq!(kind(Call::Read, Some("RATE_LIMIT_EXCEEDED"), Some(429), None), RateLimited(Some(17)));
        assert_eq!(kind(Call::Funding, None, Some(429), None), RateLimited(Some(17)));
        assert_eq!(kind(Call::Funding, Some("MAINTENANCE"), Some(503), None), Maintenance);
        assert_eq!(kind(Call::Funding, Some("FINANCIAL_FREEZE"), Some(503), None), FinancialFreeze);
        assert_eq!(kind(Call::Funding, Some("FEATURE_DISABLED"), Some(403), None), FeatureDisabled);
        assert_eq!(kind(Call::Funding, Some("PLAYER_CAPACITY"), Some(409), None), PlayerCapacity);
        assert_eq!(kind(Call::Write, Some("MATCH_NOT_FOUND"), Some(404), None), Unsupported);
        assert_eq!(kind(Call::Read, None, Some(404), None), Unsupported);
        assert_eq!(kind(Call::Read, None, Some(401), None), SignedOut);
        // A definite refusal relayed from the table: nothing reserved.
        assert_eq!(kind(Call::Funding, Some("INSUFFICIENT_FUNDS"), Some(400), None), Rejected(Some("INSUFFICIENT_FUNDS".to_string())));
        assert_eq!(kind(Call::Write, None, Some(403), None), Rejected(None));
        // Silence and server errors on a funding call: never "it failed".
        assert_eq!(kind(Call::Funding, None, None, None), Uncertain);
        assert_eq!(kind(Call::Funding, None, Some(500), None), Uncertain);
        assert_eq!(kind(Call::Funding, None, Some(503), None), Uncertain);
        assert_eq!(kind(Call::Funding, Some("SOMETHING"), Some(502), None), Uncertain);
        assert_eq!(kind(Call::Funding, None, Some(409), None), Uncertain);
        assert_eq!(kind(Call::Read, None, None, None), Uncertain);
    }

    #[test]
    fn error_sentences_say_what_happened_to_the_chips() {
        let say = |call, code: Option<&str>, status, retry| classify(call, code, status, None, retry, "Insufficient funds.").message;
        assert!(say(Call::Funding, Some("NO_MATCH"), Some(404), None).contains("Nothing was taken"));
        assert!(say(Call::Funding, Some("MATCH_PENDING"), Some(409), None).contains("Do not buy in again"));
        assert!(say(Call::Funding, None, None, None).contains("Do not buy in again"));
        assert_eq!(say(Call::Funding, Some("INSUFFICIENT_FUNDS"), Some(400), None), "The seat was refused: Insufficient funds. Nothing was taken from your wallet.");
        assert_eq!(say(Call::Read, None, Some(429), Some(1)), "Too many matchmaking requests. Try again in 1 second.");
        assert_eq!(say(Call::Read, None, Some(429), Some(42)), "Too many matchmaking requests. Try again in 42 seconds.");
        assert_eq!(say(Call::Read, None, Some(429), None), "Too many matchmaking requests. Wait a minute and try again.");
        assert!(say(Call::Funding, Some("FINANCIAL_FREEZE"), Some(503), None).contains("balance is unchanged"));
        assert!(!say(Call::Read, None, None, None).contains("buy in"));
    }

    #[test]
    fn words() {
        assert_eq!(describe(&Terms::default()), "No-limit Texas Hold'em, blinds 1/2, 6 seats");
        let plo = Terms { game_type: "omaha".to_string(), betting_structure: "pot_limit".to_string(), max_players: 2, ..Terms::default() };
        assert_eq!(describe(&plo), "Pot-limit Omaha, blinds 1/2, 2 seats");
    }
}
