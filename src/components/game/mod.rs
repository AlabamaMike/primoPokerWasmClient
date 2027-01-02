// Game table page, driven by the serverless backend.
//
// Flow: load the table (`GET /api/tables/:id`), take a seat if we do not have
// one (`POST /api/tables/:id/join`), then open the table WebSocket and render
// whatever state the table broadcasts.
//
// The backend's table object has gaps that this page works around or reports
// to the player instead of hiding. They are documented where they are handled:
// the `workaround_*` functions (dealing on an idle table, restarting after a
// stalled "finished" phase, folding a hand we were never dealt into,
// restoring our status after a reconnect: all for the older backend and
// switched off by `modern`; checking for an all-in player), `track_chips`
// (the pot),
// `log_missing_payout` (no showdown result) and `stall_reason` (hands that
// can no longer continue). Each says which defect it covers and why it stays
// inert once the backend is fixed, so it can be deleted later.
pub mod hand_rank;
mod community;
mod launch;
mod progress;
mod reconcile;
pub(crate) mod receipts;
pub mod replay;
mod tournament;
mod view;

use std::collections::HashMap;

use gloo_events::EventListener;
use gloo_timers::callback::{Interval, Timeout};
use serde_json::json;
use wasm_bindgen::JsCast;
use yew::prelude::*;
use yew_router::scope_ext::RouterScopeExt;

use crate::services::protocol::{
    CardDto, ChatRefusal, CloseCause, GameStateDto, HandResultDto, MuteEnd, PlayerDto, Refusal, TableConfig, TableEvent, TableSnapshot,
};
use crate::services::websocket_service::{self, TableSocket};
use crate::services::tournament_service::{Tournament, TournamentStatus};
use crate::services::{
    api, auth_service, matchmaking_service, seat_reconcile, notification_service, progression_service, status_service, table_service,
    tournament_service,
};
use crate::types::{AppRoute, PokerError, User};

/// Reconnection attempts before giving up: with the backoff below that is
/// a little over the 30 seconds a cash seat is held for.
const MAX_RECONNECTS: u32 = 8;
const RECONNECT_FIRST_MS: f64 = 500.0;
const RECONNECT_CAP_MS: f64 = 8_000.0;
/// The table closes a socket that sends more than 10 state requests in 10
/// seconds; stay well under it.
const MAX_SYNCS_PER_WINDOW: usize = 6;
/// The table blocks a sixth chat message within 10 seconds.
const MAX_CHATS_PER_WINDOW: usize = 5;
const RATE_WINDOW_MS: f64 = 10_500.0;
/// How long a state request sent on returning to the tab may go unanswered
/// before the connection is taken for dead.
const RESUME_PROBE_MS: f64 = 4_000.0;
pub(crate) const STALE_ACTION_TEXT: &str = "The table changed before your action arrived; please choose again.";
pub(crate) const ACTION_IN_DOUBT_TEXT: &str =
    "Your last action may or may not have been received. This is the table as it is now: if it is still your turn, choose again.";
pub(crate) const CHAT_BLOCKED_TEXT: &str =
    "Message not sent: the table's chat filter blocked it. Links and abusive language are not allowed, and no more than five messages in ten seconds.";
pub(crate) const CHAT_FILTERED_TEXT: &str =
    "Message not sent: the table's chat filter rejected it. Links and abusive language are not allowed.";
pub(crate) const CHAT_RATE_TEXT: &str =
    "Message not sent: the table allows five chat messages in ten seconds.";
pub(crate) const SPECTATOR_CHAT_TEXT: &str =
    "Message not sent: players without a seat cannot chat while a hand is being played or a tournament is running.";
pub(crate) const CHAT_TOO_FAST_TEXT: &str =
    "The table allows five chat messages in ten seconds. Wait a moment, then send this one.";
/// The table said so itself (`CONNECTION_LIMIT`, close 4008).
const CONNECTION_LIMIT_TEXT: &str =
    "This table is already open in four tabs or devices for your account, which is the most a table allows. Close one of them.";
/// Tries after `CONNECTION_LIMIT` before reconnecting is given up.
const MAX_LIMIT_RETRIES: u32 = 6;
const MAX_RESEAT_ATTEMPTS: u8 = 3;
const MAX_REPAIR_ATTEMPTS: u8 = 3;
/// Presence repairs allowed over the whole life of the page.
const MAX_REPAIRS_TOTAL: u8 = 8;
/// A connection whose heartbeats go unanswered this long is treated as lost.
const HEARTBEAT_DEAD_MS: f64 = 2.5 * websocket_service::HEARTBEAT_INTERVAL_MS as f64;
const MAX_LOG_LINES: usize = 80;
const MAX_CHAT_LINES: usize = 100;
pub(crate) const CHAT_MAX_LEN: usize = 200;
/// How long the table must sit idle before this client asks for a deal. Each
/// eligible player in a higher seat adds `DEAL_STAGGER_MS`, so normally only
/// one client acts and the others are a fallback if it does not.
const DEAL_DELAY_MS: f64 = 3000.0;
const DEAL_STAGGER_MS: f64 = 3000.0;
/// The server starts the next hand 2 to 3 seconds after one finishes; only
/// well past that is a finished hand treated as stuck.
const FINISHED_GRACE_MS: f64 = 8000.0;
/// How long an `error` from the table stays next to the controls at least.
const ERROR_MIN_MS: f64 = 5000.0;
const NO_CARDS_GRACE_MS: f64 = 1500.0;
const HAND_NOTE_MS: f64 = 5000.0;
/// Seconds between table lookups while watching without a socket.
const WATCH_POLL_TICKS: u32 = 3;
/// How long a winner's seat stays highlighted.
const WINNER_MS: f64 = 6000.0;

fn now() -> f64 {
    js_sys::Date::now()
}

pub(crate) fn money(amount: i64) -> String {
    if amount < 0 {
        format!("-{}", -amount)
    } else {
        amount.to_string()
    }
}

/// Record in the browser console (debug level) that a backend workaround
/// ran, so it is easy to see whether a given server still needs it.
fn note_workaround(name: &str) {
    web_sys::console::debug_1(&format!("[table] backend workaround used: {}", name).into());
}

fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {}", rest.join(", "), last),
    }
}

#[derive(Properties, PartialEq)]
pub struct GamePageProps {
    pub room_id: String,
}

#[derive(PartialEq)]
enum Stage {
    Loading,
    NotFound,
    /// Not seated yet: ask for a buy-in.
    BuyIn,
    Joining,
    /// Seated (or sitting out with the socket open); the table drives the view.
    Live,
    Failed(String),
    /// A private club's game that is closed to us now (see `ClubGone`).
    /// The table view has been discarded and nothing reconnects.
    ClubGone(ClubGone),
    /// The server closed our connection because the account is suspended
    /// or banned (close code 4003, "Account restricted").
    Restricted,
}

#[derive(Clone, PartialEq)]
enum LogKind {
    Action,
    System,
    /// Start of a hand; rendered as a separator.
    Hand,
    /// A link to the finished hand's record; the text is its game id.
    HandLink,
}

#[derive(Clone, PartialEq)]
struct LogLine {
    kind: LogKind,
    who: String,
    text: String,
}

#[derive(Clone, PartialEq)]
struct ChatLine {
    who: String,
    text: String,
    mine: bool,
}

/// Why we asked the table to let us stand up.
#[derive(Clone, Copy, PartialEq)]
enum StandReason {
    /// Stand up and sit straight back down, which makes the server deal.
    Redeal,
    /// Sit back down with a fresh stack.
    Rebuy(i64),
    /// Keep watching without a seat.
    SitOut,
}

#[derive(Clone, Copy, PartialEq)]
enum Stand {
    /// `stand_up` sent, waiting for `stand_up_success`.
    Leaving(StandReason),
    /// `join_table` sent, waiting for `join_table_success`.
    Joining { chips: i64, seat: Option<i64> },
}

/// Why we are watching the table without a seat.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Away {
    /// We stood up. `cashed_out`: the server paid the stack into the wallet.
    SatOut { cashed_out: bool },
    /// We lost our last chips and the server gave the seat up.
    Bust,
    /// The server gave our seat up for another reason.
    Removed,
    /// Maintenance began: the table settled every seat after the hand and
    /// the stack went back to the wallet.
    Maintenance,
    /// The table released our seat without our asking and the server's
    /// record is being read: this may be a move to a busier table.
    Moving,
    /// The move's result is still unknown after several readings.
    MoveUnsettled,
    /// The move did not complete; the chips are in the wallet.
    MoveFailed,
    /// Moved here, but this page did not connect within the 30 seconds
    /// the seat was held for; the stack went back to the wallet.
    ArrivalLost,
}

/// Our last stack and seat while we watch without a seat.
#[derive(Clone, Copy, PartialEq)]
struct SatOut {
    chips: i64,
    seat: Option<i64>,
    why: Away,
}

/// Why a club game went away under us.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ClubGone {
    /// `club_access_revoked` / close 4003 "Club access revoked": we are
    /// no longer an active member (removed, banned, left, or the club was
    /// suspended).
    Revoked,
    /// A club manager closed the table (close 1000 "Table closed").
    Closed,
    /// The game answers 404 now: closed, or our membership ended.
    Unavailable,
}

/// The private club a game belongs to.
#[derive(Clone, PartialEq)]
pub(crate) struct ClubRef {
    pub id: String,
    /// Empty until the club has been read.
    pub name: String,
    /// We are the club's owner or a manager.
    pub can_host: bool,
}

/// Why the last chat message was not sent, shown above the chat box.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ChatNote {
    /// `CHAT_FILTERED`: the content was rejected.
    Filtered,
    /// `CHAT_RATE_LIMITED`; the wait is in `chat_retry_at`.
    RateLimited,
    /// Held back by this page's own count (see `MAX_CHATS_PER_WINDOW`).
    TooFast,
    /// `SPECTATOR_CHAT_DISABLED`.
    Spectators,
    /// "Chat blocked" without a code (older servers).
    Blocked,
}

/// Limits for a bet or raise, as totals in front of the player this round.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Wager {
    pub min: i64,
    pub max: i64,
    /// `max` is everything we have, as opposed to a pot-limit cap.
    pub all_in: bool,
    /// Chips we already have in front of us this round.
    pub my_bet: i64,
    /// Nobody has bet this round, so this is a bet rather than a raise.
    pub opening: bool,
}

pub struct GamePage {
    user: Option<User>,
    stage: Stage,
    config: Option<TableConfig>,
    /// A hand was running when the table was loaded over REST.
    table_active: bool,
    players: Vec<PlayerDto>,
    game: Option<GameStateDto>,
    hole_cards: Vec<CardDto>,
    socket: Option<TableSocket>,
    connected: bool,
    reconnects: u32,
    retry: Option<Timeout>,
    buy_in: String,
    bet_input: String,
    chat_input: String,
    log: Vec<LogLine>,
    chat: Vec<ChatLine>,
    /// Problems loading, joining or staying connected.
    error: Option<String>,
    /// `error` frames from the table, shown next to the controls.
    action_error: Option<String>,
    action_error_at: f64,
    /// A seat change is going through the REST leave and join calls.
    rest_rebuy: bool,
    /// We are watching and a REST join to sit back down is under way.
    rest_joining: bool,
    /// The server names hand numbers, which only the newer backend does: it
    /// deals, restarts and tracks presence by itself, so the workarounds for
    /// the older backend stay off (see `tick`).
    modern: bool,
    /// Another connection for this player took the table over.
    replaced: bool,
    /// The browser reported that the network is gone.
    offline: bool,
    /// When the table last answered a heartbeat on this connection.
    last_ack: Option<f64>,
    /// Community cards of this hand already listed in the hand history.
    board_logged: usize,
    /// Server hand number of the last state seen.
    hand_number: Option<i64>,
    /// `hole_cards` have been matched to a hand by a table state.
    cards_bound: bool,
    /// Turn (by `turn_key`) for which `workaround_check_all_in` has acted.
    auto_checked: String,
    /// At least one table state has been taken in.
    roster_known: bool,
    repairs_total: u8,
    /// Ticks spent watching without a socket (see `tick`).
    watch_ticks: u32,
    /// Hand whose header line is in the hand history (see `track_chips`).
    header_key: String,
    /// Bring our seat into view above the action bar after the next render.
    show_seat: bool,
    /// An action was sent and the table has not answered yet.
    action_pending: bool,
    /// When the pending action was sent; the table has not accepted it yet.
    action_sent_at: Option<f64>,
    /// The server refused our chat message with "Chat muted".
    chat_muted: bool,
    /// When that mute ends, as far as the server said.
    mute_end: MuteEnd,
    /// Why the last chat message was not sent. A message the filter
    /// refused is not shown again anywhere.
    chat_blocked: Option<ChatNote>,
    /// Until when the table takes no chat from this connection
    /// (`CHAT_RATE_LIMITED` with `retryAfter`).
    chat_retry_at: Option<f64>,
    /// The table said this connection is one too many (`CONNECTION_LIMIT`):
    /// seconds to wait before trying again.
    limit_hit: Option<u64>,
    /// Connections in a row refused with `CONNECTION_LIMIT`.
    limit_refusals: u32,
    /// The table said the account is restricted (`account_restricted`):
    /// "ban" or "suspension", and when it ends.
    restriction: Option<(String, Option<f64>)>,
    /// The private club this game belongs to; `None` at a public game.
    club: Option<ClubRef>,
    /// The table said our club membership is gone (`club_access_revoked`).
    club_revoked: bool,
    /// Reads of the live seat that said "unknown" or failed (see `launch::seat_step`).
    seat_tries: u8,
    /// The table we were moved to is being asked about (see `launch::seat_read`).
    destination_asked: Option<String>,
    destination_read: bool,
    seat_timer: Option<Timeout>,
    /// The live seat stayed unknown: the form is held back.
    seat_hold: bool,
    /// The live seat as last read while seated without a connection.
    seat_now: Option<matchmaking_service::SeatRead>,
    /// The server's record for us here is being read (see `reconcile`).
    join_checking: bool,
    /// A buy-in or leave without a definite result: what the reads said.
    join_doubt: Option<(seat_reconcile::Facts, &'static str)>,
    /// What kind of request is being settled.
    settling: Option<seat_reconcile::Kind>,
    /// This connection has shown a full private state made for this
    /// player at this table. Nothing is acted on before it has.
    verified: bool,
    _unresolved_events: EventListener,
    /// The community game (Phase 8D) this table is; see `community`.
    community: Option<String>,
    /// Our role in its group, as last read.
    role: Option<crate::services::community_service::Role>,
    /// The server answered `SPECTATOR_ONLY` to a seat request.
    refused_as_viewer: bool,
    /// The public picture for a member without a seat.
    briefing: Option<crate::services::protocol::Briefing>,
    briefing_at: f64,
    /// A club challenge's sides: (club id, name).
    side_names: Vec<(String, String)>,
    side_names_asked: bool,
    _role_events: EventListener,
    /// A later frame of a hand carried another deal commitment than the
    /// receipt saved for it (the hand's id).
    deal_changed: Option<String>,
    /// A manager is asked to confirm closing the table.
    close_confirm: bool,
    /// The close request is under way.
    closing: bool,
    /// When we sent our recent chat messages (see `MAX_CHATS_PER_WINDOW`).
    chat_times: Vec<f64>,
    /// The table's revision on the last frame of this connection.
    state_version: Option<u64>,
    /// The revision of the last full state reply on this connection: what
    /// a compact state request may name as `knownVersion`.
    synced_version: Option<u64>,
    /// When we sent our recent state requests on this connection.
    sync_times: Vec<f64>,
    /// An action was sent and the connection dropped (or the answer never
    /// came) before the table showed its effect. It is never sent again.
    action_in_doubt: bool,
    /// Something for the player about their own action, from this page
    /// (not the server's words), and when it was set.
    action_note: Option<(&'static str, f64)>,
    /// This connection got as far as `connection_established`.
    opened: bool,
    /// The tournament table the current connection was opened on
    /// (`&table=N`), when a spectator had chosen one.
    socket_board: Option<u32>,
    _club_events: EventListener,
    /// The player's own levels and badges (see `progress.rs`).
    progress: progress::Progress,
    _progress_events: EventListener,
    /// Launch status (`primo-status`) and matchmaking state
    /// (`primo-matchmaking-state`, `primo-matchmaking`) changed.
    _launch_events: [EventListener; 3],
    /// The table refused this connection or ended the session (the `error`
    /// frame before the close); the close that follows changes nothing.
    refusal: Option<Refusal>,
    /// Closes with 4000 and no frame since the last state reply.
    bare_refusals: u8,
    /// A finished event's sockets are closed for good: connect no more.
    event_closed: bool,
    /// Where the page stands with a move to a busier table.
    move_state: launch::MoveState,
    move_timer: Option<Timeout>,
    /// Said once at the table we were moved to.
    pub(crate) arrival: Option<launch::Arrival>,
    /// The server's record of funded seats is being read before the buy-in
    /// form is offered (a seat matchmaking funded is never bought twice).
    pub(crate) seat_check: bool,
    /// We were moved here but the seat was gone when the page arrived.
    pub(crate) arrival_lost: bool,
    /// A socket of this page has been accepted at this table.
    arrived: bool,
    /// This table's id, for the code that has no `ctx` at hand.
    room: String,
    seat_reloads: u8,
    /// The consent control: a change is on its way; the last refusal.
    pub(crate) consent_busy: bool,
    /// Reading the seat's consent from the server (see `read_consent`).
    pub(crate) consent_read: launch::ConsentRead,
    consent_read_at: f64,
    consent_wanted: bool,
    consent_timer: Option<Timeout>,
    pub(crate) consent_error: Option<String>,
    /// The table refused a chat line because chat is off or paused.
    pub(crate) chat_gate: Option<String>,
    /// Credential rechecks after `4003` closes since the last state reply.
    session_rechecks: u32,
    /// When the table last closed the connection for sending too much.
    rate_closed_at: Option<f64>,
    /// Reconnecting by itself has been given up (see the error shown).
    halted: bool,
    /// The "Invite a friend" dialog is open.
    invite_open: bool,
    /// The tab is hidden.
    hidden: bool,
    /// When a state request was sent on returning to the tab.
    resume_probe_at: Option<f64>,
    /// When the table last sent anything on this connection.
    last_frame_at: f64,
    _visibility: EventListener,
    /// The chat message last sent, to put back if it was refused.
    chat_unsent: String,
    /// The last hand result shown (`gameId`), to ignore a repeat.
    last_result: Option<String>,
    /// When the table last sent a state (see `tick`, watching).
    last_state_at: f64,
    /// Tournament mode (see `tournament.rs`); empty at a cash table.
    tourney: tournament::Tourney,

    // Hand tracking (see `track_chips`).
    hands_seen: u32,
    /// `game_started` arrived and the first state of that hand has not.
    fresh_hand: bool,
    /// A hand is running and has not been summarised in the log yet.
    hand_open: bool,
    /// We saw this hand from its first state, so `contributed` is complete.
    pot_complete: bool,
    contributed: HashMap<String, i64>,
    last_chips: HashMap<String, i64>,
    last_phase: String,
    /// Actions seen this hand; part of the key that restarts the turn clock.
    actions_seen: u32,
    turn_key: String,
    turn_since: f64,
    /// Outcome of the previous hand, shown on the table for a few seconds.
    hand_note: Option<(String, f64)>,
    /// Password typed for a private table; sent with the join.
    password: String,
    /// Hole cards the server has shown for other players (player id -> cards).
    revealed: HashMap<String, Vec<CardDto>>,
    /// Winners the server named for the hand just played (player id -> amount).
    winners: HashMap<String, Option<i64>>,
    winners_at: f64,
    /// The server announced a result for the current hand.
    result_seen: bool,
    /// The server has, at some point, named a winner or added chips to a
    /// stack after a hand: it pays out, so the "no payout" note is wrong.
    payouts_seen: bool,
    /// A hand ended with no result from the server; say so in the log at the
    /// next hand unless a payout shows up first.
    payout_note_due: bool,
    payout_note_logged: bool,

    // Seat and session (see `tick`).
    stand: Option<Stand>,
    /// The `seat_reconcile` attempt claimed for the request in `stand`.
    stand_attempt: Option<String>,
    /// Full state replies on this connection that did not prove our seat,
    /// and the timer that asks for the next one.
    unproven: u8,
    proof_timer: Option<Timeout>,
    proof_asked_at: f64,
    /// Counts the rooms this page has shown (see `GameMsg::JoinEnded`).
    epoch: u32,
    sat_out: Option<SatOut>,
    rebuy_input: String,
    idle_key: String,
    idle_since: f64,
    reseat_attempts: u8,
    finished_since: Option<f64>,
    restart_requested: bool,
    restart_fold_sent: bool,
    /// When the table last answered `request_state_sync` on this connection.
    synced_at: Option<f64>,
    /// Hand (by `hands_seen`) in which we folded for lack of cards.
    auto_folded: Option<u32>,
    repairing: bool,
    repair_attempts: u8,
    repair_timer: Option<Timeout>,

    confirm_leave: bool,
    leaving: bool,
    leave_timer: Option<Timeout>,
    leave_sent: bool,
    /// Ask the table for a fresh state on the next tick (see `tick`).
    resync_wanted: bool,
    /// Text for the screen-reader live region.
    announce: String,
    log_ref: NodeRef,
    chat_ref: NodeRef,
    /// Scroll these lists to the bottom after the next render.
    stick_log: bool,
    stick_chat: bool,
    unread_chat: u32,
    _tick: Interval,
    _keys: EventListener,
    _network: [EventListener; 2],
}

pub enum GameMsg {
    /// Our role in a community game's group was read or changed.
    RoleChanged,
    /// The member watching asks for the briefing again.
    AskBriefing,
    /// The names of a club challenge's sides were read.
    SideNames(Vec<(String, String)>),
    /// The note about a changed deal commitment was read.
    DismissDeal,
    /// The club of this game was read: (club id, name and whether we host).
    /// `Err(true)`: the club says we are not a member (any more).
    ClubLoaded(String, Result<(String, bool), bool>),
    /// A club changed (`primo-club` window event, with its club id).
    ClubChanged(String),
    /// Progress may have changed (`primo-progress` window event).
    ProgressChanged,
    ProgressRead(Box<progression_service::Progression>),
    /// The challenge board was read (after a hand or event we took part in).
    ChallengesRead(Box<crate::services::challenge_service::Board>),
    /// A manager asks to close the empty club table (true), or backs out.
    AskClose(bool),
    CloseTable,
    TableClosed(Result<(), String>),
    Loaded(Result<Option<TableSnapshot>, String>),
    SetBuyIn(String),
    SubmitBuyIn,
    Joined(Result<(), String>),
    Event(TableEvent),
    Reconnect,
    Act(&'static str),
    Wager,
    SetBet(String),
    SetChat(String),
    SendChat,
    ChatToBottom,
    ChatScrolled,
    AskLeave,
    CancelLeave,
    Leave,
    DoLeave,
    Left,
    DismissError,
    Tick,
    Key(String),
    SitOut,
    SetRebuy(String),
    /// The browser went offline (true) or came back online (false).
    Network(bool),
    /// Play from this tab although another connection has the table.
    TakeOver,
    Rebuy,
    RetryDeal,
    Bounced,
    SetPassword(String),
    Resync,
    /// A lookup of the tournament came back.
    EventLoaded(Result<Box<Tournament>, String>),
    /// A spectator chose a tournament table.
    WatchTable(u32),
    WatchLoaded(u32, Result<Box<TableSnapshot>, String>),
    /// Names of players at other tables arrived.
    NamesLearned,
    /// Open or close the final standings.
    Standings(bool),
    /// The tab became visible (true) or hidden.
    Visible(bool),
    /// Open or close the "Invite a friend" dialog.
    Invite(bool),
    /// After a `4003` close: the session still works (`Some(true)`), is
    /// gone (`Some(false)`), or the server could not be asked.
    CredentialsChecked(Option<bool>),
    /// The launch status changed (`primo-status`): render again.
    LaunchChanged,
    /// Matchmaking state changed; `true` when the inbox says a move happened.
    MatchChanged(bool),
    /// The server's matchmaking record was read (true) or could not be.
    MatchRead(bool),
    /// The live seat (`currentSeat`) was read; `Err(true)`: the server has none for this table.
    SeatRead(Result<Box<matchmaking_service::SeatRead>, bool>),
    ReadSeat,
    CheckSeatAgain,
    /// A buy-in ended (seated, refused, held back or not known).
    /// (The last member of these replies is the room generation they
    /// were asked in: a reply for a room the page has left is dropped.)
    JoinEnded(Box<seat_reconcile::JoinEnd>, bool, u32),
    /// The reads of seat, table and wallet gave their verdict.
    SeatSettled(Box<seat_reconcile::Verdict>, u32),
    /// "Check again" on a result that is not known.
    CheckJoin,
    /// The unresolved record changed (here or in another tab).
    UnresolvedChanged,
    LeaveEnded(Box<seat_reconcile::LeaveEnd>, u32),
    /// The leave of a rebuy-by-leaving did not end in "left": no buy-in
    /// followed.
    RebuyLeaveEnded(Box<seat_reconcile::LeaveEnd>, u32),
    /// Time to read the record again for a released seat.
    MoveCheck,
    /// The player set the consent to be moved to a busier table.
    Consent(bool),
    ConsentSet(Result<bool, String>),
    /// Time to read the seat's consent; and (table id, read or not) its answer.
    ConsentWanted,
    ConsentRead(String, bool),
    DismissArrival,
}

/// The text for a refused sit, buy-in or rebuy: the launch and seat
/// priority codes get their own sentence (and the launch status is read
/// again); anything else keeps the server's words. Never retried here.
fn join_error(error: PokerError, asked: launch::Asked) -> String {
    let code = api::error_code(&error).unwrap_or_default().to_string();
    if code == "SPECTATOR_ONLY" {
        return community::WATCH_ONLY_TEXT.to_string();
    }
    let said = error_text(error);
    match launch::gate_text(&code, asked, &said) {
        Some(text) => {
            let _ = status_service::rejected(&code);
            text
        }
        None => said,
    }
}

fn error_text(error: PokerError) -> String {
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message) => message,
        other => other.to_string(),
    }
}

/// True when a key press belongs to a form field rather than the table.
fn typing_target(event: &web_sys::Event) -> bool {
    let Some(element) = event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    else {
        return false;
    };
    matches!(
        element.tag_name().to_ascii_lowercase().as_str(),
        "input" | "textarea" | "select"
    ) || element.has_attribute("contenteditable")
}

fn near_bottom(node: &NodeRef) -> bool {
    node.cast::<web_sys::Element>()
        .map_or(true, |el| el.scroll_height() - el.scroll_top() - el.client_height() < 48)
}

/// On small screens the turn controls are a bar fixed to the bottom of the
/// screen, which can lie over our own seat. Scroll just far enough that the
/// seat is in view above the bar; the stylesheet gives the seat a
/// `scroll-margin-bottom` of the bar's height (none on wide screens, where
/// this does nothing unless the seat is off screen).
fn show_own_seat() {
    let seat = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector(".pp-game-page .pp-seat.me").ok().flatten());
    let Some(seat) = seat else { return };
    // `scrollIntoView({ block: "nearest" })`, called through `js_sys`
    // because the typed binding for the options needs another web-sys feature.
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"block".into(), &"nearest".into());
    if let Ok(function) = js_sys::Reflect::get(&seat, &"scrollIntoView".into()) {
        if let Some(function) = function.dyn_ref::<js_sys::Function>() {
            let _ = function.call1(&seat, &options);
        }
    }
}

fn scroll_to_bottom(node: &NodeRef) {
    if let Some(element) = node.cast::<web_sys::Element>() {
        element.set_scroll_top(element.scroll_height());
    }
}

impl Component for GamePage {
    type Message = GameMsg;
    type Properties = GamePageProps;

    fn create(ctx: &Context<Self>) -> Self {
        let user = auth_service::stored_user().filter(|_| auth_service::is_signed_in());
        let tick = {
            let link = ctx.link().clone();
            Interval::new(1_000, move || link.send_message(GameMsg::Tick))
        };
        let keys = {
            let link = ctx.link().clone();
            let document = web_sys::window()
                .and_then(|window| window.document())
                .expect("the page runs in a browser document");
            EventListener::new(&document, "keydown", move |event| {
                let Some(key_event) = event.dyn_ref::<web_sys::KeyboardEvent>() else { return };
                if key_event.ctrl_key() || key_event.meta_key() || key_event.alt_key() || key_event.repeat() {
                    return;
                }
                let key = key_event.key();
                // Escape always reaches the page (it closes the leave dialog);
                // letters only when the player is not typing somewhere.
                if key == "Escape" || !typing_target(event) {
                    link.send_message(GameMsg::Key(key));
                }
            })
        };
        let network = {
            let window = web_sys::window().expect("the page runs in a browser window");
            let offline = ctx.link().callback(|_: ()| GameMsg::Network(true));
            let online = ctx.link().callback(|_: ()| GameMsg::Network(false));
            [
                EventListener::new(&window, "offline", move |_| offline.emit(())),
                EventListener::new(&window, "online", move |_| online.emit(())),
            ]
        };
        // The notification socket's silent `club_changed` frames, passed on
        // by the app shell: our role or membership in a club changed.
        let club_events = {
            let link = ctx.link().clone();
            let window = web_sys::window().expect("the page runs in a browser window");
            EventListener::new(&window, notification_service::CLUB_EVENT, move |event| {
                let club_id = crate::components::clubs::event_club(event).unwrap_or_default();
                link.send_message(GameMsg::ClubChanged(club_id));
            })
        };
        let progress_events = {
            let link = ctx.link().clone();
            let window = web_sys::window().expect("the page runs in a browser window");
            EventListener::new(&window, progression_service::PROGRESS_EVENT, move |_| {
                link.send_message(GameMsg::ProgressChanged);
            })
        };
        let launch_events = {
            let window = web_sys::window().expect("the page runs in a browser window");
            let status = ctx.link().clone();
            let state = ctx.link().clone();
            let inbox = ctx.link().clone();
            [
                EventListener::new(&window, status_service::STATUS_EVENT, move |_| status.send_message(GameMsg::LaunchChanged)),
                EventListener::new(&window, matchmaking_service::STATE_EVENT, move |_| state.send_message(GameMsg::MatchChanged(false))),
                EventListener::new(&window, matchmaking_service::CHANGED_EVENT, move |_| inbox.send_message(GameMsg::MatchChanged(true))),
            ]
        };
        let visibility = {
            let document = web_sys::window()
                .and_then(|window| window.document())
                .expect("the page runs in a browser document");
            let link = ctx.link().clone();
            EventListener::new(&document, "visibilitychange", move |_| {
                link.send_message(GameMsg::Visible(!websocket_service::tab_hidden()));
            })
        };
        let mut page = Self {
            user,
            stage: Stage::Loading,
            config: None,
            table_active: false,
            players: Vec::new(),
            game: None,
            hole_cards: Vec::new(),
            socket: None,
            connected: false,
            reconnects: 0,
            retry: None,
            buy_in: String::new(),
            bet_input: String::new(),
            chat_input: String::new(),
            log: Vec::new(),
            chat: Vec::new(),
            error: None,
            action_error: None,
            action_error_at: 0.0,
            rest_rebuy: false,
            rest_joining: false,
            modern: false,
            replaced: false,
            offline: false,
            last_ack: None,
            board_logged: 0,
            hand_number: None,
            cards_bound: false,
            auto_checked: String::new(),
            roster_known: false,
            repairs_total: 0,
            watch_ticks: 0,
            header_key: String::new(),
            show_seat: false,
            action_pending: false,
            action_sent_at: None,
            chat_muted: false,
            chat_blocked: None,
            chat_times: Vec::new(),
            state_version: None,
            synced_version: None,
            sync_times: Vec::new(),
            action_in_doubt: false,
            action_note: None,
            opened: false,
            socket_board: None,
            _club_events: club_events,
            progress: progress::Progress::default(),
            _progress_events: progress_events,
            _launch_events: launch_events,
            refusal: None,
            bare_refusals: 0,
            event_closed: false,
            move_state: launch::MoveState::Idle,
            move_timer: None,
            arrival: launch::take_arrival(&ctx.props().room_id),
            seat_check: false,
            arrival_lost: false,
            arrived: false,
            room: ctx.props().room_id.clone(),
            seat_reloads: 0,
            consent_busy: false,
            consent_read: launch::ConsentRead::Reading,
            consent_read_at: 0.0,
            consent_wanted: true,
            consent_timer: None,
            consent_error: None,
            chat_gate: None,
            session_rechecks: 0,
            rate_closed_at: None,
            halted: false,
            mute_end: MuteEnd::Unknown,
            chat_retry_at: None,
            limit_hit: None,
            limit_refusals: 0,
            restriction: None,
            club: None,
            club_revoked: false,
            seat_tries: 0,
            destination_asked: None,
            destination_read: false,
            seat_timer: None,
            seat_hold: false,
            seat_now: None,
            join_checking: false,
            join_doubt: None,
            settling: None,
            verified: false,
            _unresolved_events: {
                let link = ctx.link().clone();
                let window = web_sys::window().expect("the page runs in a browser window");
                EventListener::new(&window, seat_reconcile::CHANGED_EVENT, move |_| link.send_message(GameMsg::UnresolvedChanged))
            },
            community: None,
            role: None,
            refused_as_viewer: false,
            briefing: None,
            briefing_at: 0.0,
            side_names: Vec::new(),
            side_names_asked: false,
            _role_events: {
                let link = ctx.link().clone();
                let window = web_sys::window().expect("the page runs in a browser window");
                EventListener::new(&window, crate::services::community_service::ROLE_EVENT, move |_| link.send_message(GameMsg::RoleChanged))
            },
            deal_changed: None,
            close_confirm: false,
            closing: false,
            invite_open: false,
            hidden: websocket_service::tab_hidden(),
            resume_probe_at: None,
            last_frame_at: 0.0,
            _visibility: visibility,
            chat_unsent: String::new(),
            last_result: None,
            last_state_at: 0.0,
            tourney: tournament::Tourney::default(),
            hands_seen: 0,
            fresh_hand: false,
            hand_open: false,
            pot_complete: false,
            contributed: HashMap::new(),
            last_chips: HashMap::new(),
            last_phase: String::new(),
            actions_seen: 0,
            turn_key: String::new(),
            turn_since: now(),
            hand_note: None,
            password: String::new(),
            revealed: HashMap::new(),
            winners: HashMap::new(),
            winners_at: 0.0,
            result_seen: false,
            payouts_seen: false,
            payout_note_due: false,
            payout_note_logged: false,
            stand: None,
            stand_attempt: None,
            unproven: 0,
            proof_timer: None,
            proof_asked_at: 0.0,
            epoch: 0,
            sat_out: None,
            rebuy_input: String::new(),
            idle_key: String::new(),
            idle_since: now(),
            reseat_attempts: 0,
            finished_since: None,
            restart_requested: false,
            restart_fold_sent: false,
            synced_at: None,
            auto_folded: None,
            repairing: false,
            repair_attempts: 0,
            repair_timer: None,
            confirm_leave: false,
            leaving: false,
            leave_timer: None,
            leave_sent: false,
            resync_wanted: false,
            announce: String::new(),
            log_ref: NodeRef::default(),
            chat_ref: NodeRef::default(),
            stick_log: false,
            stick_chat: false,
            unread_chat: 0,
            _tick: tick,
            _keys: keys,
            _network: network,
        };
        if page.user.is_some() {
            page.load_table(ctx);
        } else {
            Self::go_to_login(ctx);
        }
        page
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        if let GameMsg::Loaded(Ok(Some(snapshot))) = &msg {
            self.note_club(ctx, snapshot.club_id.as_deref());
            self.note_community(ctx, snapshot.community_id.as_deref());
        }
        match msg {
            GameMsg::ClubLoaded(id, result) => {
                let Some(club) = self.club.as_mut().filter(|club| club.id == id) else { return false };
                match result {
                    Ok((name, can_host)) => {
                        club.name = name;
                        club.can_host = can_host;
                        if !can_host {
                            self.close_confirm = false;
                        }
                    }
                    // The club is closed to us; so are its games, whether
                    // or not the table's socket has said so yet.
                    Err(true) if matches!(self.stage, Stage::Live | Stage::BuyIn | Stage::Joining) => {
                        self.end_club(ClubGone::Revoked);
                    }
                    // (Any other failure leaves the label as it is.)
                    Err(_) => return false,
                }
                true
            }
            GameMsg::ClubChanged(id) => {
                // Our role may have changed (the Close table control), or
                // our membership ended: read the club again.
                if self.club.as_ref().is_some_and(|club| id.is_empty() || club.id == id)
                    && !matches!(self.stage, Stage::ClubGone(_))
                {
                    self.read_club(ctx);
                }
                false
            }
            GameMsg::ProgressChanged => {
                self.progress_changed(ctx);
                false
            }
            GameMsg::ProgressRead(progression) => self.progress_read(*progression),
            GameMsg::ChallengesRead(board) => self.challenges_read(*board),
            GameMsg::AskClose(open) => {
                self.close_confirm = open && self.can_close_table();
                true
            }
            GameMsg::CloseTable => {
                if !self.can_close_table() || self.closing {
                    return false;
                }
                self.closing = true;
                self.error = None;
                let table_id = ctx.props().room_id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // (The lobby's club game list closes tables the same way.)
                    let result = crate::components::lobby::lobby_data::close_club_table(&table_id).await;
                    link.send_message(GameMsg::TableClosed(result));
                });
                true
            }
            GameMsg::TableClosed(result) => {
                self.closing = false;
                self.close_confirm = false;
                match result {
                    Ok(()) => {
                        self.leaving = true;
                        self.socket = None;
                        self.connected = false;
                        if let Some(navigator) = ctx.link().navigator() {
                            navigator.push(&self.home_route());
                        }
                    }
                    // 409: someone sat down meanwhile. Show the table as
                    // it is now.
                    Err(error) => {
                        self.error = Some(format!("The table was not closed: {}", error));
                        self.load_table(ctx);
                    }
                }
                true
            }
            GameMsg::RoleChanged => self.role_changed(ctx),
            GameMsg::AskBriefing => self.briefing_asked(),
            GameMsg::SideNames(names) => {
                self.side_names = names;
                true
            }
            GameMsg::DismissDeal => {
                self.deal_changed = None;
                true
            }
            GameMsg::Loaded(Err(error))
                if self.members_only()
                    && matches!(self.stage, Stage::Live | Stage::BuyIn)
                    && error.to_ascii_lowercase().contains("table not found") =>
            {
                // A club game answers 404 to anyone who is not an active
                // member, and once it is closed: it is gone for us.
                self.end_club(ClubGone::Unavailable);
                true
            }
            GameMsg::Loaded(Ok(Some(snapshot)))
                if snapshot.tournament.is_some()
                    || snapshot.config.as_ref().map_or(false, |c| c.game_format == "tournament") =>
            {
                self.load_tournament(ctx, snapshot);
                true
            }
            GameMsg::Loaded(Ok(Some(snapshot))) => {
                if self.members_only() {
                    // A club game is reached from its club, never from the
                    // lobby's list of tables this browser has used.
                    table_service::forget_table(&ctx.props().room_id);
                } else {
                    table_service::remember_table(&ctx.props().room_id);
                }
                if let Some(config) = &snapshot.config {
                    if self.buy_in.is_empty() {
                        self.buy_in = config.min_buy_in.to_string();
                    }
                    if self.rebuy_input.is_empty() {
                        self.rebuy_input = config.min_buy_in.to_string();
                    }
                }
                self.config = snapshot.config;
                self.table_active = snapshot.is_active;
                self.modern |= snapshot.hand_number.is_some();
                let my_id = self.my_id();
                let seated = snapshot.players.iter().any(|p| p.id == my_id);
                if seated {
                    // (Also when we were watching: we have a seat again,
                    // taken from another tab or by a join that got through.)
                    self.players = snapshot.players;
                    self.sat_out = None;
                    self.stage = Stage::Live;
                    self.open_socket(ctx);
                } else if self.stage == Stage::Live && (self.sat_out.is_some() || self.me().is_some()) {
                    // No seat, at a table we were playing or watching: keep
                    // the table on screen (`apply_state` notes a lost seat)
                    // and follow it through lookups (see `tick`), because
                    // the table socket is for seated players only.
                    self.socket = None;
                    self.connected = false;
                    self.retry = None;
                    self.reconnects = 0;
                    self.error = None;
                    self.apply_state(ctx, snapshot.players, snapshot.game_state);
                } else {
                    self.players = snapshot.players;
                    self.stage = Stage::BuyIn;
                    if !self.arrived && self.arrival.take().is_some() {
                        // Moved here, but the 30 seconds the seat is held
                        // for ran out before this page connected: the
                        // table says we are not seated. The stack was
                        // settled to the wallet; read it again.
                        self.arrival_lost = true;
                        auth_service::forget_wallet();
                        self.announce = "Your seat at this table was released before the page connected. Your chips went back to your wallet.".to_string();
                    }
                    // A seat matchmaking funded here (Quick Seat, Accept, a
                    // move) must never be bought a second time: read the
                    // server's record before the form can be used.
                    if !self.members_only() && auth_service::is_signed_in() && matchmaking_service::supported() && self.seat_reloads != launch::SEAT_CHECK_DONE {
                        // `currentSeat` is the live answer; `lastMatch`
                        // alone never decides (it can stay "seated" after
                        // the seat was released).
                        self.seat_check = true;
                        self.seat_hold = false;
                        self.read_seat(ctx);
                    }
                    // A community game shows its members the public
                    // picture while they hold no seat.
                    self.watch_community(ctx);
                }
                // A buy-in or leave of an earlier page or another tab may
                // have no definite result yet: read before anything else.
                self.settle_if_unresolved(ctx);
                true
            }
            GameMsg::Loaded(Ok(None)) => {
                table_service::forget_table(&ctx.props().room_id);
                self.stage = Stage::NotFound;
                true
            }
            GameMsg::Loaded(Err(error)) => {
                if self.stage == Stage::Live && self.sat_out.is_some() {
                    // A failed lookup while watching; the next one is soon.
                    return false;
                }
                if self.stage == Stage::Live {
                    // A reload during reconnection failed; keep trying.
                    self.schedule_reconnect(ctx);
                } else if self.stage != Stage::BuyIn && error.to_ascii_lowercase().contains("table not found") {
                    // The server answers 404 "Table not found" for a table
                    // that was never there or has been removed.
                    self.stage = Stage::NotFound;
                } else if self.stage != Stage::BuyIn {
                    self.stage = Stage::Failed(error);
                } else {
                    self.error = Some(error);
                }
                true
            }
            GameMsg::SetBuyIn(value) => {
                self.buy_in = value;
                true
            }
            GameMsg::SetPassword(value) => {
                self.password = value;
                false
            }
            GameMsg::SubmitBuyIn => {
                let Some(config) = &self.config else { return false };
                let amount = self.buy_in.trim().parse::<i64>().unwrap_or(-1);
                if amount < config.min_buy_in || amount > config.max_buy_in {
                    self.error = Some(format!(
                        "Buy-in must be a whole number of chips between {} and {}",
                        money(config.min_buy_in),
                        money(config.max_buy_in)
                    ));
                    return true;
                }
                if self.seat_check || self.buy_in_closed() || self.stage != Stage::BuyIn {
                    return false;
                }
                match seat_reconcile::may_buy_in(&self.room) {
                    Ok(()) => {}
                    Err(seat_reconcile::Hold::Unresolved(_)) | Err(seat_reconcile::Hold::SeatFunded) => {
                        // Nothing is sent: whether the seat is ours
                        // already is read from the server first.
                        self.error = None;
                        self.settle_seat(ctx);
                        return true;
                    }
                    Err(hold) => {
                        // Nothing is sent: maintenance, the freeze, or a
                        // seat request whose result is not known yet.
                        self.error = Some(hold.text());
                        return true;
                    }
                }
                self.error = None;
                self.stage = Stage::Joining;
                self.start_join(ctx, amount, launch::Asked::Seat);
                true
            }
            // A reply asked for in another room says nothing about this one.
            GameMsg::JoinEnded(_, _, epoch) | GameMsg::SeatSettled(_, epoch) | GameMsg::LeaveEnded(_, epoch) | GameMsg::RebuyLeaveEnded(_, epoch)
                if reconcile::stale(epoch, self.epoch) =>
            {
                false
            }
            GameMsg::JoinEnded(end, rebuy, _) => self.join_ended(ctx, *end, if rebuy { launch::Asked::Rebuy } else { launch::Asked::Seat }),
            GameMsg::SeatSettled(verdict, _) => self.seat_settled(ctx, *verdict),
            GameMsg::RebuyLeaveEnded(end, _) => self.rebuy_leave_ended(ctx, *end),
            GameMsg::CheckJoin => {
                self.check_seat_once(ctx);
                true
            }
            GameMsg::UnresolvedChanged => self.unresolved_changed(ctx),
            GameMsg::LeaveEnded(end, _) => self.leave_ended(ctx, *end),
            GameMsg::Joined(Err(error)) if self.rest_joining => {
                // Still watching; the form stays for another try.
                self.rest_joining = false;
                self.action_error = Some(error);
                self.action_error_at = now();
                true
            }
            GameMsg::Joined(Err(error)) if error == community::WATCH_ONLY_TEXT => {
                // `SPECTATOR_ONLY`: a viewer. The form goes; watching goes on.
                self.rest_rebuy = false;
                self.rest_joining = false;
                self.stage = Stage::BuyIn;
                self.refused_as_viewer();
                true
            }
            GameMsg::Joined(Ok(())) => {
                self.arrival_lost = false;
                self.briefing = None;
                if self.members_only() {
                    table_service::forget_table(&ctx.props().room_id);
                }
                if std::mem::take(&mut self.rest_rebuy) {
                    self.system("You rebought and sat down again");
                }
                if std::mem::take(&mut self.rest_joining) {
                    self.system("You sat down again");
                    self.action_error = None;
                }
                self.stage = Stage::Live;
                self.reseat_attempts = 0;
                self.sat_out = None;
                self.stand = None;
                self.open_socket(ctx);
                true
            }
            GameMsg::Joined(Err(error)) => {
                self.rest_rebuy = false;
                self.stage = Stage::BuyIn;
                self.error = Some(error);
                // The seat count on screen may be stale (table full, say).
                self.load_table(ctx);
                true
            }
            GameMsg::Event(event) => self.handle_event(ctx, event),
            GameMsg::Network(true) => {
                self.offline = true;
                if self.stage == Stage::Live && !self.leaving && !self.replaced {
                    // Whatever the socket still claims, nothing gets through.
                    self.socket = None;
                    self.connected = false;
                    self.verified = false;
                    self.retry = None;
                    self.drop_pending_action();
                    // (No close event comes for a socket dropped here.)
                    self.clear_stand();
                    self.system("You are offline. The table will reconnect when the network is back.");
                }
                true
            }
            GameMsg::Network(false) => {
                self.offline = false;
                if self.stage == Stage::Live && !self.leaving && !self.replaced && self.socket.is_none() && !self.halted {
                    self.reconnects = 0;
                    self.error = None;
                    self.schedule_reconnect(ctx);
                }
                true
            }
            GameMsg::Invite(open) => {
                self.invite_open = open && self.can_invite();
                true
            }
            GameMsg::Visible(visible) => {
                self.hidden = !visible;
                if !visible || self.stage != Stage::Live || self.leaving || self.replaced || self.halted {
                    return false;
                }
                if self.connected {
                    // Back in the tab: ask once for the table as it is now.
                    // Timers were throttled meanwhile, so judge the
                    // connection by this request, not by old heartbeats.
                    if self.last_ack.is_some() {
                        self.last_ack = Some(now());
                    }
                    if self.request_sync() {
                        self.resume_probe_at = Some(now());
                    }
                } else if self.socket.is_none() && self.retry.is_none() && !self.offline && self.sat_out.is_none() {
                    self.reconnects = 0;
                    self.error = None;
                    self.schedule_reconnect(ctx);
                }
                true
            }
            GameMsg::CredentialsChecked(result) => {
                match result {
                    Some(true) => {
                        self.system("Your sign-in is still valid; reconnecting to the table");
                        self.schedule_reconnect(ctx);
                    }
                    // The session is gone; the request that found out has
                    // already signed us out and left a note for the login page.
                    Some(false) => {
                        self.retry = None;
                        self.halted = true;
                        if auth_service::is_signed_in() {
                            // (Not reached in practice: the refused request
                            // signs out.) Ends the session as a revoked
                            // one, not as a suspension or ban.
                            api::socket_refused("Session expired");
                        }
                        Self::go_to_login(ctx);
                    }
                    None => self.schedule_reconnect(ctx),
                }
                true
            }
            GameMsg::LaunchChanged => {
                if status_service::feature_blocked(status_service::Feature::Chat).is_none() {
                    self.chat_gate = None;
                }
                true
            }
            GameMsg::MatchChanged(inbox) => {
                // The inbox says a seat of ours was moved: if this table
                // released our seat, read the record now rather than later.
                if inbox && matches!(self.move_state, launch::MoveState::Released { .. }) && self.move_timer.is_some() {
                    self.move_timer = None;
                    self.read_match(ctx);
                }
                if inbox && self.can_consent() && self.consent_timer.is_none() {
                    // Something about matchmaking changed (perhaps the
                    // consent, on another device): one read, a second on.
                    let link = ctx.link().clone();
                    self.consent_timer = Some(Timeout::new(1_000, move || link.send_message(GameMsg::ConsentWanted)));
                }
                true
            }
            GameMsg::ConsentWanted => {
                self.read_consent(ctx);
                false
            }
            GameMsg::ConsentRead(table_id, read) => {
                if table_id == ctx.props().room_id {
                    self.consent_read = if read { launch::ConsentRead::Read } else { launch::ConsentRead::Failed };
                }
                true
            }
            GameMsg::MoveCheck => {
                self.move_timer = None;
                if matches!(self.move_state, launch::MoveState::Released { .. }) {
                    self.read_match(ctx);
                }
                false
            }
            GameMsg::MatchRead(ok) => self.match_read(ctx, ok),
            GameMsg::SeatRead(read) => self.seat_read(ctx, read),
            GameMsg::ReadSeat => {
                self.seat_timer = None;
                self.read_seat(ctx);
                false
            }
            GameMsg::CheckSeatAgain => {
                self.seat_hold = false;
                self.seat_tries = 0;
                self.seat_check = true;
                self.read_seat(ctx);
                true
            }
            GameMsg::Consent(enabled) => {
                if self.consent_busy || !self.can_consent() {
                    return false;
                }
                self.consent_busy = true;
                self.consent_error = None;
                let table_id = ctx.props().room_id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = matchmaking_service::set_consolidation(&table_id, enabled).await;
                    link.send_message(GameMsg::ConsentSet(result.map_err(|error| error.message)));
                });
                true
            }
            GameMsg::ConsentSet(result) => {
                self.consent_busy = false;
                match result {
                    Ok(enabled) => {
                        self.system(if enabled {
                            "You allowed the server to move you to a busier table when you are alone here"
                        } else {
                            "You will stay at this table when you are alone here"
                        });
                    }
                    Err(error) => self.consent_error = Some(error),
                }
                true
            }
            GameMsg::DismissArrival => {
                self.arrival = None;
                true
            }
            GameMsg::TakeOver => {
                self.replaced = false;
                self.reconnects = 0;
                self.error = None;
                self.system("Playing from this tab now");
                self.load_table(ctx);
                true
            }
            GameMsg::Reconnect if !auth_service::is_signed_in() => {
                // The session ended while we were away (expired, or revoked
                // by a suspension): a socket would be refused. The login
                // page shows the note the session left behind.
                self.retry = None;
                self.socket = None;
                Self::go_to_login(ctx);
                false
            }
            GameMsg::Reconnect => {
                self.retry = None;
                if self.stage != Stage::Live {
                    self.error = None;
                    if matches!(self.stage, Stage::Failed(_)) {
                        self.stage = Stage::Loading;
                    }
                }
                self.load_table(ctx);
                true
            }
            GameMsg::Act(action) => {
                if !self.can_act() {
                    return false;
                }
                match action {
                    "check" if self.to_call() > 0 => return false,
                    "call" if !self.can_call() => return false,
                    _ => {}
                }
                self.send_action(action, None);
                true
            }
            GameMsg::Wager => {
                if !self.can_act() {
                    return false;
                }
                let Some(wager) = self.wager_bounds() else { return false };
                let Some(total) = self.bet_total().filter(|t| (wager.min..=wager.max).contains(t)) else {
                    return false;
                };
                if self.modern && wager.all_in && total == wager.max {
                    // "Send `all_in` to put in the remaining stack": this
                    // also covers a stack too short for a full raise.
                    self.send_action("all_in", None);
                    return true;
                }
                let action = if wager.opening { "bet" } else { "raise" };
                // The backend takes the chips added on top of what is already
                // in front of the player.
                self.send_action(action, Some(total - wager.my_bet));
                true
            }
            GameMsg::SetBet(value) => {
                self.bet_input = value;
                true
            }
            GameMsg::SetChat(value) => {
                self.chat_blocked = None;
                self.chat_input = value.chars().take(CHAT_MAX_LEN).collect();
                true
            }
            GameMsg::SendChat => {
                let message = self.chat_input.trim().to_string();
                if message.is_empty() || self.socket.is_none() || self.spectator_chat_closed() {
                    return false;
                }
                let at = now();
                if self.chat_retry_at.is_some_and(|until| at < until) {
                    // The table said when it takes chat again; a message
                    // sent before then would only be refused once more.
                    self.chat_blocked = Some(ChatNote::RateLimited);
                    return true;
                }
                self.chat_retry_at = None;
                self.chat_times.retain(|sent| at - sent < RATE_WINDOW_MS);
                if self.chat_times.len() >= MAX_CHATS_PER_WINDOW {
                    // The server would answer "Chat blocked" and drop it.
                    self.chat_blocked = Some(ChatNote::TooFast);
                    return true;
                }
                self.chat_times.push(at);
                self.chat_blocked = None;
                if let (Some(socket), Some(user)) = (&self.socket, &self.user) {
                    socket.send(
                        "chat_message",
                        json!({ "playerId": user.id.to_string(), "message": message }),
                    );
                    self.chat_unsent = message;
                    self.chat_input.clear();
                    self.stick_chat = true;
                }
                true
            }
            GameMsg::ChatToBottom => {
                self.stick_chat = true;
                self.unread_chat = 0;
                true
            }
            GameMsg::ChatScrolled => {
                if self.unread_chat > 0 && near_bottom(&self.chat_ref) {
                    self.unread_chat = 0;
                    return true;
                }
                false
            }
            GameMsg::AskLeave if self.is_tournament() => {
                // Nothing is given up by going: the seat stays in the event.
                if self.in_event() && self.me().is_some() && !self.replaced {
                    self.confirm_leave = true;
                    true
                } else {
                    self.leave_tournament(ctx);
                    false
                }
            }
            GameMsg::Leave if self.is_tournament() => {
                self.confirm_leave = false;
                self.leave_tournament(ctx);
                true
            }
            GameMsg::SitOut | GameMsg::Rebuy if self.is_tournament() => false,
            GameMsg::AskLeave => {
                if self.replaced {
                    // The seat is in use from another tab: just go, without
                    // giving it up (see `abandon_seat`).
                    if let Some(navigator) = ctx.link().navigator() {
                        navigator.push(&self.home_route());
                    }
                    false
                } else if self.in_live_hand() {
                    self.confirm_leave = true;
                    true
                } else {
                    ctx.link().send_message(GameMsg::Leave);
                    false
                }
            }
            GameMsg::CancelLeave => {
                self.confirm_leave = false;
                true
            }
            GameMsg::Leave => {
                self.confirm_leave = false;
                self.leaving = true;
                self.retry = None;
                if self.is_my_turn() && self.connected {
                    // Leaving while the table waits on us would freeze the
                    // hand for everyone else (the server keeps waiting for a
                    // player who is gone), so fold first and leave once the
                    // table has taken it (see `apply_state`), or shortly
                    // after if it says nothing.
                    if self.send_action("fold", None) {
                        let link = ctx.link().clone();
                        self.leave_timer = Some(Timeout::new(2_000, move || link.send_message(GameMsg::DoLeave)));
                    } else {
                        // No fold went out (this connection has not proved
                        // whose seat it is): the leave itself ends the turn.
                        ctx.link().send_message(GameMsg::DoLeave);
                    }
                } else {
                    ctx.link().send_message(GameMsg::DoLeave);
                }
                true
            }
            GameMsg::DoLeave => {
                if std::mem::replace(&mut self.leave_sent, true) {
                    return false;
                }
                self.leave_timer = None;
                if let Some(socket) = &self.socket {
                    socket.mute();
                }
                // The socket stays open until the leave has gone through:
                // the server only tells the other players about a change of
                // seats when a socket closes, so closing it afterwards is
                // what makes our seat disappear on their screens.
                let table_id = ctx.props().room_id.clone();
                let link = ctx.link().clone();
                if self.stage != Stage::Live || self.sat_out.is_some() {
                    // No seat of ours here: there is nothing to leave.
                    link.send_message(GameMsg::Left);
                } else if self.is_tournament() {
                    // (A tournament seat cannot be cashed out; the server
                    // says so, and the page goes either way.)
                    wasm_bindgen_futures::spawn_local(async move {
                        let _ = table_service::post_leave(&table_id).await;
                        link.send_message(GameMsg::Left);
                    });
                } else {
                    // Sent once. A lost or "not at table" answer is
                    // confirmed by reading the seat and the wallet.
                    let epoch = self.epoch;
                    wasm_bindgen_futures::spawn_local(async move {
                        let end = seat_reconcile::leave(&table_id).await;
                        link.send_message(GameMsg::LeaveEnded(Box::new(end), epoch));
                    });
                }
                true
            }
            GameMsg::Left => {
                self.socket = None;
                self.connected = false;
                if !self.is_tournament() {
                    // The seat matchmaking may have funded is given up.
                    matchmaking_service::forget_funded_seat(&ctx.props().room_id);
                }
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&self.home_route());
                }
                false
            }
            GameMsg::DismissError => {
                self.error = None;
                true
            }
            GameMsg::Tick => {
                let progress = self.stage == Stage::Live && self.progress_tick(ctx);
                // (A seat's deadline counts down while we are cut off.)
                let counting = self.seat_now.is_some() && !self.connected;
                self.tick(ctx) || progress || counting
            }
            GameMsg::Key(key) => self.handle_key(ctx, &key),
            GameMsg::SitOut => {
                if !self.can_stand() || self.stand.is_some() {
                    return false;
                }
                self.request_stand(ctx, StandReason::SitOut);
                true
            }
            GameMsg::SetRebuy(value) => {
                self.rebuy_input = value;
                true
            }
            GameMsg::Rebuy => {
                let Some(amount) = self.rebuy_amount() else { return false };
                if self.stand.is_some() || self.rest_joining || self.buy_in_closed() {
                    return false;
                }
                if seat_reconcile::unresolved(&self.room).is_some() {
                    self.settle_seat(ctx);
                    return true;
                }
                if let Some(hold) = launch::funding_hold().or_else(|| self.move_hold()) {
                    self.action_error = Some(hold);
                    self.action_error_at = now();
                    return true;
                }
                if self.sat_out.is_some() {
                    self.rest_join(ctx, amount);
                } else if self.can_stand() {
                    self.request_stand(ctx, StandReason::Rebuy(amount));
                } else if self.can_rebuy_by_leaving() {
                    self.workaround_rebuy_by_leaving(ctx, amount);
                } else {
                    return false;
                }
                true
            }
            GameMsg::RetryDeal => {
                self.reseat_attempts = 0;
                self.idle_since = now() - DEAL_STAGGER_MS * 10.0;
                true
            }
            GameMsg::Bounced => {
                // Give the table a moment to register the close before the
                // frame that restores our status.
                let link = ctx.link().clone();
                self.repair_timer = Some(Timeout::new(400, move || link.send_message(GameMsg::Resync)));
                false
            }
            GameMsg::EventLoaded(result) => self.event_loaded(ctx, result),
            GameMsg::WatchTable(number) => self.watch_table(ctx, number),
            GameMsg::WatchLoaded(number, result) => self.watch_loaded(number, result),
            GameMsg::NamesLearned => true,
            GameMsg::Standings(open) => {
                self.tourney.standings_open = open;
                true
            }
            GameMsg::Resync => {
                self.proof_timer = None;
                self.repair_timer = None;
                self.repairing = false;
                self.request_sync();
                true
            }
        }
    }

    fn changed(&mut self, ctx: &Context<Self>, old_props: &Self::Properties) -> bool {
        if ctx.props().room_id != old_props.room_id {
            self.abandon_seat(&old_props.room_id);
            // Whatever was asked for the old room is answered for the old
            // room: its replies are dropped, its unanswered stand-up is
            // marked so (read when that table is opened again), and no
            // check, doubt or leave of it is shown here.
            self.clear_stand();
            self.epoch = self.epoch.wrapping_add(1);
            self.join_checking = false;
            self.join_doubt = None;
            self.settling = None;
            self.verified = false;
            self.rest_rebuy = false;
            self.leaving = false;
            self.leave_sent = false;
            self.confirm_leave = false;
            self.leave_timer = None;
            self.tourney = tournament::Tourney::default();
            self.socket = None;
            self.connected = false;
            self.players.clear();
            self.game = None;
            self.hole_cards.clear();
            self.log.clear();
            self.chat.clear();
            self.stand = None;
            self.sat_out = None;
            self.rest_joining = false;
            self.replaced = false;
            self.roster_known = false;
            self.hand_open = false;
            self.fresh_hand = false;
            self.contributed.clear();
            self.last_chips.clear();
            self.hand_note = None;
            self.error = None;
            self.action_error = None;
            self.refusal = None;
            self.bare_refusals = 0;
            self.event_closed = false;
            self.halted = false;
            self.retry = None;
            self.reconnects = 0;
            self.move_state = launch::MoveState::Idle;
            self.move_timer = None;
            self.seat_check = false;
            self.arrival_lost = false;
            self.arrived = false;
            self.seat_reloads = 0;
            self.consent_busy = false;
            self.consent_read = launch::ConsentRead::Reading;
            self.consent_read_at = 0.0;
            self.consent_wanted = true;
            self.consent_timer = None;
            self.consent_error = None;
            self.config = None;
            self.club = None;
            self.seat_tries = 0;
            self.destination_asked = None;
            self.destination_read = false;
            self.seat_timer = None;
            self.seat_hold = false;
            self.seat_now = None;
            self.community = None;
            self.role = None;
            self.refused_as_viewer = false;
            self.briefing = None;
            self.briefing_at = 0.0;
            self.side_names.clear();
            self.side_names_asked = false;
            self.deal_changed = None;
            self.buy_in.clear();
            self.rebuy_input.clear();
            self.room = ctx.props().room_id.clone();
            self.arrival = launch::take_arrival(&ctx.props().room_id);
            self.stage = Stage::Loading;
            self.load_table(ctx);
        }
        true
    }

    fn rendered(&mut self, _ctx: &Context<Self>, _first_render: bool) {
        if std::mem::take(&mut self.stick_log) {
            scroll_to_bottom(&self.log_ref);
        }
        if std::mem::take(&mut self.stick_chat) {
            scroll_to_bottom(&self.chat_ref);
        }
        if std::mem::take(&mut self.show_seat) {
            show_own_seat();
        }
    }

    fn destroy(&mut self, ctx: &Context<Self>) {
        // Navigating away inside the app: give the seat up, because a seated
        // player who is not there stalls every hand at their turn.
        self.abandon_seat(&ctx.props().room_id);
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        self.view_page(ctx)
    }
}

impl GamePage {
    fn my_id(&self) -> String {
        self.user.as_ref().map(|u| u.id.to_string()).unwrap_or_default()
    }

    fn me(&self) -> Option<&PlayerDto> {
        let my_id = self.my_id();
        self.players.iter().find(|p| p.id == my_id)
    }

    fn my_seat(&self) -> Option<i64> {
        self.me().map(|p| p.position)
    }

    fn player_name(&self, id: &str) -> Option<String> {
        self.players.iter().find(|p| p.id == id).map(|p| p.username.clone())
    }

    fn betting_game(&self) -> Option<&GameStateDto> {
        self.game.as_ref().filter(|g| g.is_betting_round())
    }

    fn is_my_turn(&self) -> bool {
        match (self.betting_game(), self.me()) {
            (Some(game), Some(me)) => !me.is_folded && game.current_player.as_deref() == Some(me.id.as_str()),
            _ => false,
        }
    }

    /// We are in a hand that is still being played.
    fn in_live_hand(&self) -> bool {
        self.betting_game().is_some()
            && self.me().map_or(false, |me| !me.is_folded)
            && !self.hole_cards.is_empty()
    }

    /// Our controls should respond: it is our turn and the table can hear us.
    fn can_act(&self) -> bool {
        self.is_my_turn()
            && self.connected
            && self.verified
            && !self.action_pending
            && !self.leaving
            && self.me().map_or(false, PlayerDto::is_active)
    }

    fn to_call(&self) -> i64 {
        match (&self.game, self.me()) {
            (Some(game), Some(me)) => (game.current_bet - me.current_bet).max(0),
            _ => 0,
        }
    }

    /// The newer backend takes a call for less than the bet as an all-in.
    /// The older one rejects a call for more chips than the player has
    /// ("Insufficient chips to call"), so there the call is not offered.
    fn can_call(&self) -> bool {
        let to_call = self.to_call();
        to_call > 0 && self.me().map_or(false, |me| me.chips >= to_call || (self.modern && me.chips > 0))
    }

    /// What a call costs us: the bet to match, or all we have if that is less.
    fn call_cost(&self) -> i64 {
        self.to_call().min(self.me().map_or(0, |me| me.chips))
    }

    /// The hand's number: the server's when it gives one, else our own count
    /// (only when we saw the hand from its start).
    fn hand_label(&self) -> Option<String> {
        match self.game.as_ref().and_then(|g| g.hand_number) {
            Some(number) => Some(format!("Hand {}", number as i64)),
            None if self.pot_complete && self.hands_seen > 0 => Some(format!("Hand {}", self.hands_seen)),
            None => None,
        }
    }

    /// Seconds the player to act has left, when the server runs a turn timer.
    fn turn_seconds_left(&self) -> Option<i64> {
        let deadline = self.betting_game()?.deadline?;
        let time_bank = self.config.as_ref().map_or(30, |c| c.time_bank).max(1);
        Some((((deadline - now()) / 1000.0).ceil() as i64).clamp(0, time_bank))
    }

    /// Limits for a bet or raise, or `None` when neither is possible.
    ///
    /// The backend's only rule is that the new total must exceed the table's
    /// current bet and be covered by the player's chips. The minimum offered
    /// here is the usual one big blind on top, or all-in when that is less.
    fn wager_bounds(&self) -> Option<Wager> {
        let game = self.betting_game()?;
        let me = self.me()?;
        let big_blind = self.config.as_ref().map_or(1, |c| c.big_blind).max(1);
        let step = game.min_raise.map_or(big_blind, |raise| (raise as i64).max(1));
        let stack_max = me.current_bet + me.chips;
        if me.chips <= 0 || stack_max <= game.current_bet {
            return None;
        }
        // Pot limit, as the server enforces it ("Bet exceeds pot limit"):
        // a bet may be up to the pot; a raise may add, on top of the call,
        // up to the pot as it stands after that call. As a total in front
        // of us that is the table's bet plus the pot plus our call.
        let max = if self.pot_limit() {
            stack_max.min(game.current_bet + self.hand_pot() + self.to_call())
        } else {
            stack_max
        };
        Some(Wager {
            min: (game.current_bet + step).min(max),
            max,
            all_in: max == stack_max,
            my_bet: me.current_bet,
            opening: game.current_bet == 0,
        })
    }

    fn pot_limit(&self) -> bool {
        self.config.as_ref().map_or(false, |c| c.betting_structure == "pot_limit")
    }

    fn game_type(&self) -> &str {
        self.config.as_ref().map_or("texas_holdem", |c| c.game_type.as_str())
    }

    /// Hole cards each player is dealt in this table's game.
    fn hole_card_count(&self) -> usize {
        match self.game_type() {
            "omaha" | "omaha_hi_lo" => 4,
            _ => 2,
        }
    }

    fn bet_total(&self) -> Option<i64> {
        self.bet_input.trim().parse::<i64>().ok()
    }

    /// The pot of the current hand: the larger of what the server reports
    /// and what `track_chips` added up. Today's server reports only the
    /// current betting round, so the tracked total wins; a server that
    /// reports the whole pot gives the same number or, when we connected
    /// mid-hand and missed bets, a larger and more accurate one.
    fn hand_pot(&self) -> i64 {
        let tracked: i64 = self.contributed.values().sum();
        tracked.max(self.game.as_ref().map_or(0, |g| g.pot))
    }

    /// The pot figure can be trusted: we saw the whole hand, or the server's
    /// own pot is at least what we tracked.
    fn pot_is_exact(&self) -> bool {
        let tracked: i64 = self.contributed.values().sum();
        self.pot_complete || self.game.as_ref().map_or(false, |g| g.pot > tracked)
    }

    /// The server lets a player stand up between hands, or once they have
    /// folded ("Cannot stand up during active hand" otherwise).
    fn can_stand(&self) -> bool {
        let Some(me) = self.me() else { return false };
        self.connected
            && match &self.game {
                None => true,
                Some(game) => {
                    me.is_folded || game.phase == "showdown" || (self.modern && game.phase == "finished")
                }
            }
    }

    /// Sit down from the watching state through the REST join, which is the
    /// one way that works on every backend (on the newer one standing up
    /// cashes the stack out, so sitting down is a new, wallet-funded buy-in).
    fn rest_join(&mut self, ctx: &Context<Self>, amount: i64) {
        self.rest_joining = true;
        self.action_error = None;
        self.start_join(ctx, amount, launch::Asked::Rebuy);
    }

    /// The buy-in to offer someone who stood up with `chips`.
    fn buy_in_for(&self, chips: i64) -> i64 {
        match &self.config {
            Some(config) => chips.clamp(config.min_buy_in, config.max_buy_in.max(config.min_buy_in)),
            None => chips,
        }
    }

    /// A broke player whom the server will not let stand up, at a table with
    /// no betting going on (see `workaround_rebuy_by_leaving`).
    pub(super) fn can_rebuy_by_leaving(&self) -> bool {
        self.connected
            && !self.rest_rebuy
            && self.me().map_or(false, |me| me.chips <= 0)
            && self.game.as_ref().map_or(false, |g| !g.is_betting_round())
            && self.finished_since.map_or(false, |since| now() - since > FINISHED_GRACE_MS)
    }

    /// BACKEND WORKAROUND (not in the brief: "a bust heads-up player is
    /// locked in a finished hand"). On the old backend the next hand fails
    /// to start when only one player has chips, the table keeps its finished
    /// hand, and standing up is refused ("Cannot stand up during active
    /// hand"), so the socket rebuy is impossible. Leaving and joining again
    /// over REST with a new buy-in always works. Only offered when a
    /// finished hand has been stuck for `FINISHED_GRACE_MS`; a backend that
    /// starts the next hand or allows standing up never gets here.
    fn workaround_rebuy_by_leaving(&mut self, ctx: &Context<Self>, amount: i64) {
        note_workaround("rebuy_by_leaving");
        self.rest_rebuy = true;
        self.stage = Stage::Joining;
        self.buy_in = amount.to_string();
        let socket = self.socket.take();
        self.connected = false;
        let table_id = ctx.props().room_id.clone();
        let link = ctx.link().clone();
        let password = self.password.clone();
        let epoch = self.epoch;
        wasm_bindgen_futures::spawn_local(async move {
            // The buy-in follows only a leave the server confirmed.
            let left = seat_reconcile::leave(&table_id).await;
            drop(socket);
            match left {
                seat_reconcile::LeaveEnd::Left { .. } => {
                    let end = seat_reconcile::join(&table_id, amount, Some(&password)).await;
                    link.send_message(GameMsg::JoinEnded(Box::new(end), true, epoch));
                }
                // Not left: no buy-in follows, and the result is said as
                // what it is, the result of the leave.
                other => link.send_message(GameMsg::RebuyLeaveEnded(Box::new(other), epoch)),
            }
        });
    }

    fn rebuy_amount(&self) -> Option<i64> {
        let config = self.config.as_ref()?;
        self.rebuy_input
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|amount| (config.min_buy_in..=config.max_buy_in).contains(amount))
    }

    /// Players the server will count when it decides whether to deal.
    fn eligible_players(&self) -> impl Iterator<Item = &PlayerDto> {
        self.players.iter().filter(|p| p.is_active() && p.chips > 0)
    }

    /// Why the current hand cannot move on, if the server has lost track of
    /// whose turn it is. This happens when the player it is waiting on leaves
    /// the table: the server never advances the turn. Nothing a remaining
    /// client can send fixes it.
    fn stall_reason(&self) -> Option<String> {
        let game = self.game.as_ref()?;
        if game.phase == "showdown" {
            return None;
        }
        let current = game.current_player.as_deref()?;
        if self.players.iter().any(|p| p.id == current) {
            return None;
        }
        if game.is_betting_round() {
            Some("The server is waiting on a player who has left the table, and it never moves on from a player who is gone. This hand cannot continue.".to_string())
        } else if self.finished_since.map_or(false, |since| now() - since > FINISHED_GRACE_MS) {
            Some("The server has not started the next hand, and the player it would take the next action from has left the table.".to_string())
        } else {
            None
        }
    }

    /// Leave for the sign-in page, unless the app is already there: the
    /// app-wide notification socket is told about a revoked session or a
    /// restriction at the same moment and its owner navigates too.
    fn go_to_login(ctx: &Context<Self>) {
        if ctx.link().route::<AppRoute>() == Some(AppRoute::Login) {
            return;
        }
        if let Some(navigator) = ctx.link().navigator() {
            navigator.push(&AppRoute::Login);
        }
    }

    /// We have no seat and the table takes no chat from spectators now:
    /// during a live hand, and for the whole of a running tournament
    /// (`SPECTATOR_CHAT_DISABLED`).
    pub(super) fn spectator_chat_closed(&self) -> bool {
        if self.me().is_some() {
            return false;
        }
        if self.is_tournament() {
            return self.event().map_or(false, |event| event.status == TournamentStatus::Running);
        }
        self.betting_game().is_some()
    }

    /// Put a chat message the table did not deliver back in the box,
    /// unless the player has typed something else meanwhile.
    fn restore_unsent_chat(&mut self) {
        if self.chat_input.is_empty() {
            self.chat_input = std::mem::take(&mut self.chat_unsent);
        } else {
            self.chat_unsent.clear();
        }
    }

    /// Whole seconds until the table takes chat from this connection again.
    pub(super) fn chat_wait_seconds(&self) -> Option<u64> {
        let left = self.chat_retry_at? - now();
        (left > 0.0).then(|| (left / 1_000.0).ceil() as u64)
    }

    /// When the mute ends, in the browser's own date format. `None` when
    /// it has no end, or the server did not say.
    pub(super) fn mute_end_text(&self) -> Option<String> {
        let MuteEnd::At(at) = self.mute_end else { return None };
        let date = js_sys::Date::new(&at.into());
        Some(date.to_locale_string("default", &js_sys::Object::new()).into())
    }

    pub(super) fn chat_note_text(&self, note: ChatNote) -> String {
        match note {
            ChatNote::Filtered => CHAT_FILTERED_TEXT.to_string(),
            ChatNote::RateLimited => match self.chat_wait_seconds() {
                Some(1) => format!("{} Try again in 1 second.", CHAT_RATE_TEXT),
                Some(seconds) => format!("{} Try again in {} seconds.", CHAT_RATE_TEXT, seconds),
                None => format!("{} Try again now.", CHAT_RATE_TEXT),
            },
            ChatNote::TooFast => CHAT_TOO_FAST_TEXT.to_string(),
            ChatNote::Spectators => SPECTATOR_CHAT_TEXT.to_string(),
            ChatNote::Blocked => CHAT_BLOCKED_TEXT.to_string(),
        }
    }

    /// Take note of the club a table state names, and read the club once
    /// (its name for the label, our role for the close control).
    fn note_club(&mut self, ctx: &Context<Self>, club_id: Option<&str>) {
        let Some(id) = club_id.filter(|id| !id.is_empty()) else { return };
        if self.club.as_ref().is_some_and(|club| club.id == id) {
            return;
        }
        self.club = Some(ClubRef { id: id.to_string(), name: String::new(), can_host: false });
        self.read_club(ctx);
    }

    fn read_club(&self, ctx: &Context<Self>) {
        let Some(id) = self.club.as_ref().map(|club| club.id.clone()) else { return };
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = table_service::club_of_game(&id).await;
            link.send_message(GameMsg::ClubLoaded(id, result));
        });
    }

    /// Where "back" leads: the club page for a club game, else the lobby.
    pub(super) fn home_route(&self) -> AppRoute {
        match &self.club {
            Some(club) => AppRoute::Club { id: club.id.clone() },
            None if self.community.is_some() => AppRoute::Community,
            None => AppRoute::Lobby,
        }
    }

    /// A club owner or manager may close a club cash table nobody sits at.
    pub(super) fn can_close_table(&self) -> bool {
        self.club.as_ref().is_some_and(|club| club.can_host)
            && !self.is_tournament()
            && self.players.is_empty()
            && matches!(self.stage, Stage::BuyIn)
    }

    /// The club game is closed to us: discard the table, stop everything
    /// that would reconnect, and say why (see `view`). The sign-in stays.
    fn end_club(&mut self, why: ClubGone) {
        if matches!(self.stage, Stage::ClubGone(_)) {
            return;
        }
        self.club_revoked = why == ClubGone::Revoked;
        self.stage = Stage::ClubGone(why);
        self.socket = None;
        self.connected = false;
        self.retry = None;
        self.halted = true;
        self.repair_timer = None;
        self.leave_timer = None;
        self.drop_pending_action();
        self.clear_stand();
        self.sat_out = None;
        self.players.clear();
        self.game = None;
        self.hole_cards.clear();
        self.revealed.clear();
        self.winners.clear();
        self.chat.clear();
        self.log.clear();
        self.briefing = None;
        self.hand_note = None;
        self.error = None;
        self.action_error = None;
        self.invite_open = false;
        self.confirm_leave = false;
        self.close_confirm = false;
        self.tourney = tournament::Tourney::default();
        // A cash seat is settled by the server; the wallet has changed.
        auth_service::forget_wallet();
        matchmaking_service::forget_funded_seat(&self.room);
    }

    /// Friends can be invited from here: a seated player at a public cash
    /// table with a free seat. (The server only accepts listed public cash
    /// tables, and an invitation holds no seat.)
    pub(super) fn can_invite(&self) -> bool {
        self.stage == Stage::Live
            && self.club.is_none()
            && !self.is_tournament()
            && !self.replaced
            && self.me().is_some()
            && self.config.as_ref().map_or(false, |config| {
                !config.is_private && self.players.len() < config.max_players as usize
            })
    }

    fn load_table(&mut self, ctx: &Context<Self>) {
        let table_id = ctx.props().room_id.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = table_service::get_table(&table_id).await;
            link.send_message(GameMsg::Loaded(result.map_err(error_text)));
        });
    }

    fn open_socket(&mut self, ctx: &Context<Self>) {
        self.connected = false;
        self.socket = None;
        if self.event_closed {
            // `TOURNAMENT_CLOSED`: the event's tables take no connections.
            return;
        }
        self.refusal = None;
        self.verified = false;
        self.unproven = 0;
        self.proof_timer = None;
        self.synced_at = None;
        self.state_version = None;
        self.synced_version = None;
        self.sync_times.clear();
        self.opened = false;
        self.resume_probe_at = None;
        self.last_ack = None;
        self.repairing = false;
        self.repair_timer = None;
        self.socket_board = self.connect_board();
        match TableSocket::connect(
            &ctx.props().room_id,
            &self.my_id(),
            self.socket_board,
            ctx.link().callback(GameMsg::Event),
        ) {
            Ok(socket) => self.socket = Some(socket),
            Err(error) => self.error = Some(error_text(error)),
        }
    }

    fn schedule_reconnect(&mut self, ctx: &Context<Self>) {
        if self.reconnects == 0 && self.stage == Stage::Live && self.me().is_some() && self.is_public_cash() && matchmaking_service::supported() {
            // Seated and cut off: ask once how long the seat is kept.
            self.read_seat(ctx);
        }
        if self.reconnects >= MAX_RECONNECTS {
            self.error = Some("Lost connection to the table. Reload the page to try again.".to_string());
            return;
        }
        self.reconnects += 1;
        // Jittered backoff: about 0.5 s, 1 s, 2 s, 4 s, then 8 s at most.
        let base = (RECONNECT_FIRST_MS * 2f64.powi(self.reconnects as i32 - 1)).min(RECONNECT_CAP_MS);
        let delay = (base * (0.75 + 0.5 * js_sys::Math::random())).min(RECONNECT_CAP_MS) as u32;
        self.reconnect_in(ctx, delay);
    }

    fn reconnect_in(&mut self, ctx: &Context<Self>, delay: u32) {
        let link = ctx.link().clone();
        self.retry = Some(Timeout::new(delay, move || link.send_message(GameMsg::Reconnect)));
    }

    /// Ask the table for its state, once. Compact, and naming the revision
    /// we hold when this connection has had a full reply (the table then
    /// answers "unchanged" if that is still current). Kept under the
    /// table's limit on state requests; a request over it is put off (see
    /// `tick`). True when a request was sent.
    fn request_sync(&mut self) -> bool {
        if self.socket.is_none() {
            return false;
        }
        let at = now();
        self.sync_times.retain(|sent| at - sent < RATE_WINDOW_MS);
        if self.sync_times.len() >= MAX_SYNCS_PER_WINDOW {
            self.resync_wanted = true;
            return false;
        }
        self.sync_times.push(at);
        let mut payload = json!({ "playerId": self.my_id(), "compact": true });
        // Only a state we still hold may be named as known.
        if let Some(version) = self.synced_version.filter(|_| self.connected && !self.players.is_empty()) {
            payload["knownVersion"] = json!(version);
        }
        if let Some(socket) = &self.socket {
            socket.send("request_state_sync", payload);
        }
        true
    }

    /// The connection is going away: an action still unanswered may or may
    /// not have reached the table. It is never sent again; the player is
    /// told once the fresh state is here (`settle_doubt`).
    fn drop_pending_action(&mut self) {
        if self.action_sent_at.take().is_some() {
            self.action_in_doubt = true;
        }
        self.action_pending = false;
    }

    /// The fresh state has arrived after an action went unanswered.
    fn settle_doubt(&mut self) {
        if std::mem::take(&mut self.action_in_doubt) {
            self.action_note = Some((ACTION_IN_DOUBT_TEXT, now()));
            self.announce = ACTION_IN_DOUBT_TEXT.to_string();
            self.system("Your last action may or may not have been received; the table is shown as it is now");
        }
    }

    /// Send one `player_action`. False, with nothing sent, unless this
    /// connection is open and its private state has proved whose seat it
    /// speaks for (`verified`): every caller goes through this gate.
    fn send_action(&mut self, action: &str, amount: Option<i64>) -> bool {
        if !reconcile::may_send_action(self.socket.is_some(), self.connected, self.verified) {
            return false;
        }
        // The hand and revision the player was looking at: the table
        // refuses the action (RESYNC_REQUIRED) if either has moved on.
        let mut payload = json!({ "action": action, "amount": amount });
        if let Some(game_id) = self.game.as_ref().and_then(|game| game.game_id.clone()) {
            payload["expectedGameId"] = json!(game_id);
        }
        if let Some(version) = self.state_version {
            payload["expectedVersion"] = json!(version);
        }
        if let Some(socket) = &self.socket {
            socket.send("player_action", payload);
        }
        self.action_pending = true;
        self.action_sent_at = Some(now());
        self.action_error = None;
        self.action_note = None;
        true
    }

    fn request_stand(&mut self, ctx: &Context<Self>, reason: StandReason) {
        if self.socket.is_none() {
            return;
        }
        if self.modern && !self.is_tournament() {
            // Standing up cashes the stack out. The table is claimed
            // BEFORE anything is sent: with an earlier request still
            // unresolved, or a record that cannot be kept, nothing goes.
            match seat_reconcile::begin(&self.room, seat_reconcile::Kind::Leave, 0) {
                Ok(pending) => self.stand_attempt = Some(pending.attempt_id),
                Err(seat_reconcile::NoClaim::Taken(_)) => {
                    // Read only: a cash-out sent on top of an open
                    // request could not be told apart from it.
                    self.action_error = Some(reconcile::NO_SECOND_CASH_OUT_TEXT.to_string());
                    self.action_error_at = now();
                    self.settle_seat(ctx);
                    return;
                }
                Err(_) => {
                    self.action_error = Some(seat_reconcile::NOT_RECORDED_TEXT.to_string());
                    self.action_error_at = now();
                    return;
                }
            }
        }
        if let Some(socket) = &self.socket {
            socket.send("stand_up", json!({ "playerId": self.my_id() }));
        }
        self.stand = Some(Stand::Leaving(reason));
        self.action_error = None;
    }

    fn send_join(&mut self, chips: i64, seat: Option<i64>) {
        if self.modern {
            // A wallet-funded server: a seat is only ever bought by the
            // player's own press, through `seat_reconcile::join`.
            return;
        }
        if self.socket.is_none() || self.user.is_none() {
            return;
        }
        // (An older server's own socket buy-in: claimed first, like any.)
        match seat_reconcile::begin(&self.room, seat_reconcile::Kind::Join, chips) {
            Ok(pending) => self.stand_attempt = Some(pending.attempt_id),
            Err(_) => return,
        }
        if let (Some(socket), Some(user)) = (&self.socket, &self.user) {
            socket.send(
                "join_table",
                json!({
                    "playerId": user.id.to_string(),
                    "username": user.username,
                    "chipCount": chips,
                    "seatIndex": seat,
                }),
            );
            self.stand = Some(Stand::Joining { chips, seat });
            self.action_error = None;
        }
    }

    /// Give up our seat without waiting for the answer (the page is going
    /// away). Folds first when the table is waiting on us.
    fn abandon_seat(&mut self, table_id: &str) {
        // (When another tab has taken the table over, the seat is in use
        // there and must not be given up from here.)
        if self.stage != Stage::Live || self.leaving || self.replaced || self.is_tournament() {
            // (A tournament seat cannot be given up, and must not be folded
            // for: the player may be back before their turn ends.)
            return;
        }
        if self.is_my_turn() && self.connected {
            self.send_action("fold", None);
        }
        // Close the socket only after the leave (see `GameMsg::DoLeave`).
        let socket = self.socket.take();
        let table_id = table_id.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            // Sent once; if the page is gone before the answer, the next
            // page reads the server's record before any buy-in here.
            let _ = seat_reconcile::leave(&table_id).await;
            drop(socket);
        });
    }

    fn push_log(&mut self, kind: LogKind, who: &str, text: String) {
        if near_bottom(&self.log_ref) {
            self.stick_log = true;
        }
        self.log.push(LogLine { kind, who: who.to_string(), text });
        if self.log.len() > MAX_LOG_LINES {
            let overflow = self.log.len() - MAX_LOG_LINES;
            self.log.drain(..overflow);
        }
    }

    fn system(&mut self, text: impl Into<String>) {
        self.push_log(LogKind::System, "", text.into());
    }

    fn handle_key(&mut self, ctx: &Context<Self>, key: &str) -> bool {
        if key == "Escape" {
            if self.confirm_leave {
                self.confirm_leave = false;
                return true;
            }
            return false;
        }
        if self.stage != Stage::Live || self.confirm_leave || !self.can_act() {
            return false;
        }
        let message = match key.to_ascii_lowercase().as_str() {
            "f" => GameMsg::Act("fold"),
            "c" if self.to_call() == 0 => GameMsg::Act("check"),
            "c" => GameMsg::Act("call"),
            "r" | "b" => GameMsg::Wager,
            _ => return false,
        };
        ctx.link().send_message(message);
        false
    }

    fn handle_event(&mut self, ctx: &Context<Self>, event: TableEvent) -> bool {
        if !matches!(event, TableEvent::Closed(..)) {
            self.last_frame_at = now();
        }
        if let TableEvent::Deal { game_id, commitment } = &event {
            // The first commitment seen for a hand is our receipt; one
            // that differs later is said, discreetly, and the first kept.
            if self.me().is_some() && receipts::note(game_id, commitment) == receipts::Noted::Differs {
                self.deal_changed = Some(game_id.clone());
            }
            return self.deal_changed.as_deref() == Some(game_id.as_str());
        }
        if self.briefing_mode() {
            if let Some(redraw) = self.briefing_event(ctx, &event) {
                return redraw;
            }
        }
        match event {
            TableEvent::Connected => {
                let reconnected = self.reconnects > 0 || self.hand_open;
                self.opened = true;
                self.arrived = true;
                // Connected: the seat has no idle deadline any more.
                self.seat_now = None;
                // Read the seat's consent again on this connection.
                self.consent_wanted = true;
                self.limit_refusals = 0;
                self.limit_hit = None;
                self.connected = true;
                self.reconnects = 0;
                self.error = None;
                if reconnected {
                    // Hands may have come and gone while we were away.
                    self.hand_open = false;
                    self.fresh_hand = false;
                    self.contributed.clear();
                    self.last_chips.clear();
                    self.system("Reconnected to the table");
                }
                // Ask for a full sync: it is the only way to get our hole cards when
                // the hand was dealt before this socket was open. (`sync_state`
                // is a different request that does not include them.)
                self.request_sync();
                self.resume_spectating();
            }
            TableEvent::Version(version) => {
                self.state_version = Some(version);
                return false;
            }
            TableEvent::SyncProof(proof) => {
                // A full private state on this connection. Actions are
                // enabled only when it names the signed-in player and
                // this table, and says the player is seated. (The socket
                // has already refused a frame that names anyone else.)
                self.verified = proof.proves(&self.room, &self.my_id());
                self.unproven = if self.verified { 0 } else { self.unproven.saturating_add(1) };
                return false;
            }
            TableEvent::SyncRejected => {
                // Another player's or table's state: none of that frame
                // was applied, and nothing is acted on.
                self.verified = false;
                self.socket = None;
                self.connected = false;
                self.retry = None;
                self.halted = true;
                self.drop_pending_action();
                self.clear_stand();
                self.error = Some("The table answered with a state that is not yours (another player or table). Nothing can be played from this page: reload it, and sign in again if it happens once more.".to_string());
                return true;
            }
            TableEvent::SyncUnchanged => {
                self.synced_at = Some(now());
                self.session_rechecks = 0;
                if self.players.is_empty() {
                    // Nothing to keep after all: ask for the full state.
                    self.synced_version = None;
                    self.resync_wanted = true;
                }
                self.settle_doubt();
            }
            TableEvent::ResyncRequired => {
                // Not applied, and not to be sent again: show the table as
                // it is and let the player decide afresh.
                self.action_pending = false;
                self.action_sent_at = None;
                self.action_in_doubt = false;
                self.action_error = None;
                self.action_note = Some((STALE_ACTION_TEXT, now()));
                self.announce = STALE_ACTION_TEXT.to_string();
                self.system("The table changed before your action arrived; it was not played");
                self.request_sync();
            }
            TableEvent::TableState { players, game, numbered, tourney } => {
                self.modern |= numbered;
                if self.take_tournament_state(ctx, tourney, &players) {
                    self.apply_state(ctx, players, game);
                }
            }
            TableEvent::TournamentComplete(event, names) => {
                for (id, name) in &names {
                    tournament_service::remember_name(id, name);
                }
                self.take_tournament(ctx, *event);
            }
            // A table a spectator chose is shown from lookups (see
            // `Tourney::watch`); the socket's hands belong to another table.
            TableEvent::GameStarted | TableEvent::HoleCards(_) | TableEvent::PlayerActed { .. } | TableEvent::HandResult(_)
                if self.tourney.off_feed() =>
            {
                return false;
            }
            TableEvent::HandResult(result)
                if result.table_number.is_some() && self.is_tournament() && result.table_number != self.tourney.table_number =>
            {
                return false;
            }
            TableEvent::SeatFreed { table_number, .. } if self.is_tournament() => {
                // These reach every table; the event says who is out, and
                // the next state who sits here.
                if table_number == self.tourney.table_number {
                    self.resync_wanted = true;
                }
                return false;
            }
            TableEvent::HeartbeatAck => {
                self.last_ack = Some(now());
                return false;
            }
            TableEvent::SeatFreed { .. } => {
                // The table state that follows says who is left.
                self.resync_wanted = true;
                return false;
            }
            TableEvent::Synced { players, mut game, tourney } => {
                self.synced_version = self.state_version;
                self.session_rechecks = 0;
                self.bare_refusals = 0;
                self.settle_doubt();
                if !self.take_tournament_state(ctx, tourney, &players) {
                    return true;
                }
                // (The older backend puts a `handNumber` in this reply too,
                // though nowhere else, so it says nothing about `modern`.)
                self.synced_at = Some(now());
                // The sync reply leaves out who has the button and the blinds.
                if let (Some(new), Some(old)) = (&mut game, &self.game) {
                    if new.dealer_id.is_none() {
                        new.dealer_id = old.dealer_id.clone();
                        new.small_blind_id = old.small_blind_id.clone();
                        new.big_blind_id = old.big_blind_id.clone();
                    }
                }
                self.apply_state(ctx, players, game);
                if reconcile::proof_missing(self.verified, self.stage == Stage::Live && self.sat_out.is_none() && self.me().is_some()) {
                    // The table shows us seated but this reply did not
                    // prove it: ask for a full one again, a few times,
                    // then say why the buttons stay off.
                    if self.unproven <= reconcile::MAX_UNPROVEN {
                        self.synced_version = None;
                        let link = ctx.link().clone();
                        self.proof_timer = Some(Timeout::new(2_000, move || link.send_message(GameMsg::Resync)));
                    } else if self.unproven == reconcile::MAX_UNPROVEN + 1 {
                        self.action_note = Some((reconcile::UNPROVEN_TEXT, now()));
                        self.announce = reconcile::UNPROVEN_TEXT.to_string();
                        self.system(reconcile::UNPROVEN_TEXT);
                    }
                }
            }
            TableEvent::GameStarted => {
                self.finish_hand();
                self.hole_cards.clear();
                self.cards_bound = false;
                self.revealed.clear();
                // The last hand's result belongs to the last hand.
                self.winners.clear();
                self.hand_note = None;
                self.board_logged = 0;
                self.fresh_hand = true;
            }
            TableEvent::HoleCards(cards) => {
                self.hole_cards = cards;
                // The next table state says which hand they belong to.
                self.cards_bound = false;
            }
            TableEvent::PlayerActed { player_id, username, action, amount, automatic } => {
                self.actions_seen += 1;
                let mut text = self.describe_action(&player_id, &action, amount.unwrap_or(0));
                if automatic {
                    text.push_str(" (time ran out)");
                }
                if action == "fold" {
                    // The next hand can start before another state arrives.
                    if let Some(player) = self.players.iter_mut().find(|p| p.id == player_id) {
                        player.is_folded = true;
                    }
                }
                // A fold sent only to restart a finished hand is not play.
                if self.betting_game().is_some() {
                    self.push_log(LogKind::Action, &username, text);
                }
            }
            TableEvent::Chat { username, message } => {
                let mine = self.user.as_ref().map_or(false, |u| u.username == username);
                if mine {
                    // Our message went through: any mute has ended.
                    self.chat_blocked = None;
                    self.chat_muted = false;
                    self.chat_unsent.clear();
                }
                if mine || near_bottom(&self.chat_ref) {
                    self.stick_chat = true;
                } else {
                    self.unread_chat += 1;
                }
                self.chat.push(ChatLine { who: username, text: message, mine });
                if self.chat.len() > MAX_CHAT_LINES {
                    let overflow = self.chat.len() - MAX_CHAT_LINES;
                    self.chat.drain(..overflow);
                }
            }
            TableEvent::StoodUp { chip_count, seat_index, cashed_out } => {
                let seat = seat_index.or_else(|| self.my_seat());
                let away = SatOut { chips: chip_count, seat, why: Away::SatOut { cashed_out } };
                // The table's own answer to our stand-up: definite.
                if let Some(attempt) = self.stand_attempt.take() {
                    seat_reconcile::answered(&self.room, &attempt);
                }
                if cashed_out {
                    // The seat matchmaking may have funded is gone, whatever
                    // follows: the next buy-in here is a new one.
                    matchmaking_service::forget_funded_seat(&ctx.props().room_id);
                }
                match self.stand.take() {
                    Some(Stand::Leaving(StandReason::Redeal)) => self.send_join(chip_count, seat_index),
                    Some(Stand::Leaving(StandReason::Rebuy(amount))) => {
                        self.system(format!("You rebought for {} chips", money(amount)));
                        // If the join fails we are left watching, with the form.
                        self.sat_out = Some(away);
                        self.hole_cards.clear();
                        self.rest_join(ctx, amount);
                    }
                    _ => {
                        self.sat_out = Some(away);
                        self.rebuy_input = self.buy_in_for(chip_count).to_string();
                        self.hole_cards.clear();
                        self.system(if cashed_out {
                            format!("You stood up; {} chips went back to your wallet", money(chip_count))
                        } else {
                            "You are sitting out".to_string()
                        });
                    }
                }
            }
            TableEvent::Seated => {
                if self.sat_out.take().is_some() {
                    self.system("You sat back down");
                }
                self.stand = None;
                if let Some(attempt) = self.stand_attempt.take() {
                    seat_reconcile::answered(&self.room, &attempt);
                }
            }
            TableEvent::RosterChanged => {
                self.resync_wanted = true;
                return false;
            }
            TableEvent::ActionAccepted(chips) => {
                self.action_sent_at = None;
                // The hand can end on this action with no table state in
                // between, so take our new stack from here.
                let my_id = self.my_id();
                if let (Some(chips), Some(me)) = (chips, self.players.iter_mut().find(|p| p.id == my_id)) {
                    me.chips = chips;
                }
                self.action_error = None;
                self.restart_fold_sent = false;
            }
            TableEvent::GameEnded(message) => {
                self.finish_hand();
                self.game = None;
                self.hole_cards.clear();
                self.finished_since = None;
                self.idle_since = now();
                if !message.is_empty() {
                    self.system(message);
                }
            }
            TableEvent::HandResult(result) => self.show_hand_result(result),
            TableEvent::ChatRefused(refusal) => {
                // Never the action bar's business, and the refused text is
                // never put in the transcript or in a note.
                match refusal {
                    ChatRefusal::Muted(end) => {
                        // A staff mute: the server answers every chat
                        // message with this and sends nothing to the table.
                        self.chat_muted = true;
                        self.mute_end = end;
                        self.chat_blocked = None;
                        self.restore_unsent_chat();
                        self.announce = format!("Your chat is muted{}. The message was not sent.", match self.mute_end_text() {
                            Some(until) => format!(" until {}", until),
                            None => String::new(),
                        });
                    }
                    ChatRefusal::Filtered | ChatRefusal::Blocked => {
                        // The filter (links, abuse) refused it. The text is
                        // dropped: not in the transcript, not back in the box.
                        self.chat_unsent.clear();
                        let note = if refusal == ChatRefusal::Filtered { ChatNote::Filtered } else { ChatNote::Blocked };
                        self.chat_blocked = Some(note);
                        self.announce = self.chat_note_text(note);
                    }
                    ChatRefusal::RateLimited { retry_after } => {
                        // Too many in ten seconds; nothing wrong with the
                        // words (the table counts before it filters), so
                        // they go back in the box for when the wait is over.
                        let seconds = retry_after.unwrap_or(10).clamp(1, 60);
                        self.chat_retry_at = Some(now() + seconds as f64 * 1_000.0);
                        self.restore_unsent_chat();
                        self.chat_blocked = Some(ChatNote::RateLimited);
                        self.announce = self.chat_note_text(ChatNote::RateLimited);
                    }
                    ChatRefusal::SpectatorsOff => {
                        // It passed the filter; keep it for after the hand.
                        self.restore_unsent_chat();
                        self.chat_blocked = Some(ChatNote::Spectators);
                        self.announce = self.chat_note_text(ChatNote::Spectators);
                    }
                }
            }
            TableEvent::ConnectionLimit { retry_after } => {
                // A fifth connection for this player. The table closes it
                // with 4008 next (see `Closed`); say why straight away.
                self.limit_hit = Some(retry_after.unwrap_or(10));
                self.error = Some(CONNECTION_LIMIT_TEXT.to_string());
            }
            TableEvent::AccountRestricted { kind, expires_at } => {
                // Suspended or banned; the close with 4003 follows.
                self.restriction = Some((kind, expires_at));
                self.retry = None;
            }
            TableEvent::CommunityAccessRevoked => self.end_club(ClubGone::Revoked),
            // Seated players never see these; a stray one changes nothing.
            TableEvent::Briefing(_) | TableEvent::Deal { .. } => return false,
            TableEvent::WatchOnly => self.refused_as_viewer(),
            TableEvent::ClubAccessRevoked => {
                // No longer a member of the club; the close with 4003
                // "Club access revoked" follows. Nothing more is shown.
                self.end_club(ClubGone::Revoked);
            }
            TableEvent::UnknownBoard => return self.board_unknown(),
            TableEvent::SpectatorJoined { players, game, tourney } => {
                // The state of the table a spectator switched to. It is
                // not a reply to a state request, so a compact request may
                // not name its revision.
                self.synced_version = None;
                self.tourney.switch_answered();
                if !self.take_tournament_state(ctx, tourney, &players) {
                    return true;
                }
                self.synced_at = Some(now());
                self.apply_state(ctx, players, game);
            }
            TableEvent::TournamentMoved { to_table, .. } => return self.note_move(to_table),
            TableEvent::TournamentEliminated { player_id, place, prize } => {
                return self.note_elimination(&player_id, place, prize);
            }
            TableEvent::ServiceStatus(frame) => {
                // The shell keeps the status; maintenance, a freeze or a
                // switched-off feature shows through it. Nothing at the
                // table is hidden or stopped by this frame.
                status_service::note_frame(&frame);
            }
            TableEvent::Refused(refusal) => return self.refused(ctx, refusal, true),
            TableEvent::Gated { code, message } => self.gated(&code, &message),
            TableEvent::TableMoved { source_table_id, table_id, seat_index } => {
                let here = ctx.props().room_id.clone();
                let (state, step) = launch::on_frame(&self.move_state, &here, &source_table_id, &table_id, seat_index);
                self.move_state = state;
                return self.move_step(ctx, step);
            }
            TableEvent::Error(error) => {
                self.action_pending = false;
                self.action_sent_at = None;
                // An `error` frame does not say which request it answers
                // (an action, a chat line, the stand-up). It is therefore
                // not taken as the stand-up's refusal: the claim stays,
                // marked unanswered, and the server's record is read.
                let unanswered = self.stand.is_some() && self.stand_attempt.is_some();
                self.request_unanswered(reconcile::UNTIED_ERROR_TEXT);
                match self.stand.take() {
                    // A hand started before our stand-up arrived: all is well.
                    Some(Stand::Leaving(StandReason::Redeal)) => return true,
                    Some(Stand::Joining { chips, seat: Some(_) }) if error.contains("seat") => {
                        // Someone took our seat in the meantime; take any other.
                        self.send_join(chips, None);
                        return true;
                    }
                    Some(Stand::Joining { chips, .. }) => {
                        // We are standing with our chips; offer to sit again.
                        self.sat_out = Some(SatOut { chips, seat: None, why: Away::SatOut { cashed_out: false } });
                        self.rebuy_input = self.buy_in_for(chips).to_string();
                    }
                    _ => {}
                }
                if error.contains("not active") {
                    self.workaround_restore_presence(ctx);
                }
                if std::mem::take(&mut self.restart_fold_sent) {
                    // The answer to `workaround_restart_finished_hand`'s
                    // fold; the server had the next hand in hand after all.
                    return true;
                }
                self.action_error = Some(error);
                self.action_error_at = now();
                if unanswered {
                    self.settle_seat(ctx);
                }
            }
            TableEvent::Closed(code, reason) => {
                let opened = std::mem::take(&mut self.opened);
                self.connected = false;
                self.socket = None;
                self.verified = false;
                self.drop_pending_action();
                self.clear_stand();
                self.resume_probe_at = None;
                if self.leaving {
                    return false;
                }
                // What the close means: the frame the table sent before it
                // decides (`limit_hit`, `club_revoked`, `restriction`);
                // the close code with its reason is the fallback for a
                // lost frame. A bare 4003 or a 1006 is never read as a
                // ban, a removal or an ended session: it only leads to a
                // check of the sign-in or to a reconnect.
                let cause = CloseCause::of(code, &reason);
                let limit = self.limit_hit.take();
                if self.refusal.take().is_some() {
                    // The frame before this close said why, and the page
                    // has acted on it already.
                    return true;
                }
                if matches!(self.move_state, launch::MoveState::Going { .. }) {
                    return false;
                }
                if let Some(refusal) = Refusal::of_close(code, &reason) {
                    // The frame was lost; the close's own reason says it.
                    return self.refused(ctx, refusal, false);
                }
                if cause == CloseCause::UnknownBoard || (!opened && self.socket_board.is_some() && code == 4000) {
                    // The table a spectator had chosen is gone; connect
                    // again on table one, without counting a failure.
                    self.board_refused();
                    self.retry = None;
                    self.reconnect_in(ctx, 300);
                    return true;
                }
                if cause == CloseCause::EventEnded {
                    // A club tournament is over and its sockets are closed
                    // for good. One lookup shows the final result in case
                    // `tournament_complete` was lost.
                    self.retry = None;
                    self.load_table(ctx);
                    return true;
                }
                if cause == CloseCause::ConnectionLimit || limit.is_some() {
                    // One connection too many for this player; the four
                    // already open are untouched. Try again when the table
                    // says (a tab may have been closed by then), a few times.
                    self.retry = None;
                    self.limit_refusals += 1;
                    if self.limit_refusals > MAX_LIMIT_RETRIES {
                        self.halted = true;
                        self.error = Some(format!("{} Then reload this page.", CONNECTION_LIMIT_TEXT));
                    } else {
                        let seconds = limit.unwrap_or(10).clamp(1, 60);
                        self.error = Some(format!(
                            "{} This page tries again every {} seconds.",
                            CONNECTION_LIMIT_TEXT, seconds
                        ));
                        self.reconnect_in(ctx, seconds as u32 * 1_000 + (js_sys::Math::random() * 1_000.0) as u32);
                    }
                    return true;
                }
                if self.club_revoked || cause == CloseCause::ClubRevoked {
                    // The same close code as a restricted account or an
                    // expired session, but it is neither: the sign-in is
                    // fine, only this club's games are closed to us.
                    self.end_club(ClubGone::Revoked);
                    return true;
                }
                if self.members_only() && cause == CloseCause::TableClosed {
                    self.end_club(ClubGone::Closed);
                    return true;
                }
                let restricted = self.restriction.is_some() || cause == CloseCause::AccountRestricted;
                if code == api::RESTRICTED_CLOSE_CODE && !restricted {
                    // "Session expired": the session this socket was opened
                    // with has run out or been revoked. Ask the server once
                    // (that also renews the tokens when it can) and stop if
                    // the sign-in is really gone.
                    return self.check_sign_in(ctx, "The server ended this connection (session expired); checking your sign-in");
                }
                if code == 1009 {
                    // A message of ours was too large or not text. Sending
                    // it again would only close the next connection too.
                    self.retry = None;
                    self.halted = true;
                    self.error = Some(format!(
                        "The table closed the connection because a message from this page was too large ({}). It will not reconnect by itself: reload the page to continue.",
                        if reason.is_empty() { "code 1009" } else { reason.as_str() }
                    ));
                    return true;
                }
                if code == 1008 && reason.to_ascii_lowercase().contains("rate") {
                    // More than 60 messages or 10 state requests in 10
                    // seconds on one socket. Wait out the window; if it
                    // happens again soon, stop rather than hammer.
                    self.retry = None;
                    let again = self.rate_closed_at.map_or(false, |at| now() - at < 60_000.0);
                    self.rate_closed_at = Some(now());
                    if again {
                        self.halted = true;
                        self.error = Some(format!(
                            "The table closed the connection twice for sending too many messages (\"{}\"). Reload the page to reconnect.",
                            reason
                        ));
                    } else {
                        self.system(format!(
                            "The table closed the connection: this page sent too many messages (\"{}\"). Reconnecting in about 10 seconds.",
                            reason
                        ));
                        self.reconnect_in(ctx, 10_500 + (js_sys::Math::random() * 1_500.0) as u32);
                    }
                    return true;
                }
                if code == 1008 && self.sat_out.is_none() {
                    self.system(if reason.is_empty() {
                        "The table closed the connection (code 1008)".to_string()
                    } else if reason.eq_ignore_ascii_case("seat expired") {
                        "Your seat at this table has expired".to_string()
                    } else {
                        format!("The table closed the connection: {}", reason)
                    });
                }
                if code == api::RESTRICTED_CLOSE_CODE || restricted {
                    // Suspended or banned by the staff: the server has ended
                    // our sessions and closes every socket, and answers any
                    // further input the same way. Do not reconnect.
                    self.retry = None;
                    self.stage = Stage::Restricted;
                    self.confirm_leave = false;
                    // Signs out and leaves the reason for the login page,
                    // which the app shell then shows.
                    match self.restriction.take() {
                        // The table said which and until when; the login
                        // page shows that.
                        Some((kind, expires_at)) => api::account_restricted_with(&kind, expires_at),
                        None => api::socket_refused(&reason),
                    }
                    Self::go_to_login(ctx);
                    return true;
                }
                if self.sat_out.is_some() {
                    // Watching: the server closes the socket of a player
                    // without a seat ("Seat expired"). Lookups take over.
                    return true;
                }
                if reason.eq_ignore_ascii_case("reconnected") {
                    // The server closes a player's connection with this
                    // reason when the same player connects to the table
                    // again: another tab or device has it now. Reconnecting
                    // would only take it back and start a tug of war.
                    self.replaced = true;
                    self.retry = None;
                    self.system("This table was opened in another tab or device");
                    return true;
                }
                match launch::revalidate_for(code) {
                    // 4001 with no frame and no reason: the sign-in is
                    // checked before anything connects again.
                    Some(launch::Revalidate::SignIn) => return self.check_sign_in(ctx, "The table closed the connection without saying why; checking your sign-in"),
                    Some(launch::Revalidate::Table) => {
                        // The lookup below says whether the table is still
                        // there for us; twice without a state in between
                        // is enough.
                        self.bare_refusals += 1;
                        if self.bare_refusals > 2 {
                            self.retry = None;
                            self.halted = true;
                            self.error = Some("The table keeps refusing this connection without saying why (code 4000). It will not reconnect by itself: go back to the lobby and open the table again.".to_string());
                            return true;
                        }
                    }
                    None => {}
                }
                // Reload the table: that either reconnects us or, if the seat
                // is gone, returns to the buy-in step.
                self.schedule_reconnect(ctx);
            }
            TableEvent::Other(_) => return false,
        }
        true
    }

    fn describe_action(&self, player_id: &str, action: &str, amount: i64) -> String {
        let player = self.players.iter().find(|p| p.id == player_id);
        let in_front = player.map_or(0, |p| p.current_bet);
        let table_bet = self.game.as_ref().map_or(0, |g| g.current_bet);
        // (The player's stack here is still the one from before the action.)
        let stack = player.map(|p| p.chips);
        let all_in = |put_in: i64| if stack.map_or(false, |stack| stack > 0 && put_in >= stack) { " (all in)" } else { "" };
        match action {
            "fold" => "folds".to_string(),
            "check" => "checks".to_string(),
            "call" => {
                let owed = (table_bet - in_front).max(0);
                let cost = stack.filter(|stack| *stack > 0).map_or(owed, |stack| owed.min(stack));
                format!("calls {}{}", money(cost), all_in(owed))
            }
            "bet" | "raise" if table_bet == 0 => format!("bets {}{}", money(amount), all_in(amount)),
            "bet" | "raise" => format!("raises to {}{}", money(in_front + amount), all_in(amount)),
            other => other.to_string(),
        }
    }

    /// Take in a full table state from the server.
    fn apply_state(&mut self, ctx: &Context<Self>, players: Vec<PlayerDto>, game: Option<GameStateDto>) {
        let was_my_turn = self.is_my_turn();
        let was_seated = self.me().is_some();
        let previous_turn = self.betting_game().and_then(|g| g.current_player.clone());
        let was_broke = self.me().map_or(false, |me| me.chips <= 0);
        let old_seat = self.my_seat();

        self.last_state_at = now();
        self.note_roster_changes(&players);
        self.players = players;
        self.game = game;
        // A state that still has us to act, while the table has not yet
        // answered our action, is not about that action (a tournament
        // sends every table a state when anything in the event changes):
        // the buttons stay off, or a second click would send it twice
        // ("Not your turn"). Three seconds without an answer frees them.
        let unanswered = self.action_sent_at.map_or(false, |at| now() - at < 3_000.0);
        if !(unanswered && self.is_my_turn()) {
            self.action_pending = false;
            self.action_sent_at = None;
        }

        // Hole cards belong to one hand: drop cards that were matched to an
        // earlier hand, or that we cannot hold because we are waiting for
        // the next one.
        let hand_number = self.game.as_ref().and_then(|g| g.hand_number).map(|n| n as i64);
        if self.game.is_some() {
            if hand_number != self.hand_number && self.cards_bound {
                self.hole_cards.clear();
                // If we were dealt into this hand, the sync brings our cards.
                self.resync_wanted = true;
            }
            self.cards_bound = true;
        }
        if hand_number != self.hand_number {
            self.hand_number = hand_number;
            if self.winners_at + 1000.0 < now() {
                // A new hand that began without a `game_started` we saw.
                self.winners.clear();
            }
        }
        if self.me().map_or(false, |me| me.status == "waiting") {
            self.hole_cards.clear();
        }
        // Hole cards on the players themselves: other players' are a
        // showdown reveal, our own arrive this way on newer servers.
        let my_id = self.my_id();
        for player in &self.players {
            if let Some(cards) = player.hole_cards.as_ref().filter(|cards| !cards.is_empty()) {
                if player.id != my_id {
                    self.revealed.insert(player.id.clone(), cards.clone());
                } else if self.game.is_some() {
                    self.hole_cards = cards.clone();
                }
            }
        }
        self.track_chips();

        let phase = self.game.as_ref().map(|g| g.phase.clone()).unwrap_or_default();
        self.log_board();
        if phase != self.last_phase {
            self.restart_requested = false;
            self.finished_since = matches!(phase.as_str(), "showdown" | "finished").then(now);
            self.last_phase = phase;
        }
        if self.game.is_none() {
            self.hole_cards.clear();
        }

        // Seat. (A tournament has no seat to lose or buy: see `tournament.rs`.)
        let tournament = self.is_tournament();
        match self.me() {
            _ if tournament => {}
            Some(me) => {
                if !me.is_active() && self.connected {
                    self.workaround_restore_presence(ctx);
                } else if me.is_active() && !self.repairing {
                    self.repair_attempts = 0;
                }
            }
            None if self.stand.is_none() && self.sat_out.is_none() && !self.leaving && was_seated => {
                // The server gave our seat up. Keep watching: the board and
                // the result of the hand stay on screen, and the controls
                // offer a new buy-in.
                let draining = status_service::maintenance().is_some_and(|window| window.active);
                let why = if was_broke {
                    Away::Bust
                } else if !self.arrived && self.arrival.take().is_some() {
                    Away::ArrivalLost
                } else if draining {
                    Away::Maintenance
                } else if self.can_be_moved() {
                    Away::Moving
                } else {
                    Away::Removed
                };
                self.sat_out = Some(SatOut { chips: 0, seat: old_seat, why });
                self.hole_cards.clear();
                self.system(match why {
                    Away::Bust => "You are out of chips and the server gave up your seat",
                    Away::Maintenance => "Maintenance began: the table settled after the hand and your chips went back to your wallet",
                    Away::Moving => "The table released your seat; checking whether you were moved to a busier table",
                    Away::ArrivalLost => "The page did not connect within the 30 seconds your seat was held for: the table released it and your chips went back to your wallet",
                    _ => "The server gave up your seat",
                });
                // The stack was settled by the server: the wallet changed.
                auth_service::forget_wallet();
                matchmaking_service::forget_funded_seat(&ctx.props().room_id);
                if why == Away::Moving && self.move_state == launch::MoveState::Idle {
                    self.move_state = launch::MoveState::Released {
                        checks: 0,
                        known: matchmaking_service::last_match().map(|last| last.id),
                    };
                    self.move_check_in(ctx, 2_500);
                }
            }
            None if self.stand.is_none() && self.sat_out.is_none() && !self.leaving && !self.rest_joining => {
                // Connected without ever having had a seat here.
                self.stage = Stage::BuyIn;
                self.socket = None;
                self.connected = false;
                self.hole_cards.clear();
            }
            None => {}
        }

        if self.consent_wanted && self.can_consent() {
            self.read_consent(ctx);
        }

        // Turn.
        let turn = self.betting_game().and_then(|g| g.current_player.clone());
        let turn_key = format!("{}:{}:{:?}:{}", self.hands_seen, self.last_phase, turn, self.actions_seen);
        if turn_key != self.turn_key {
            self.turn_key = turn_key;
            self.turn_since = now();
            // The table has moved on; an old error no longer applies.
            if now() - self.action_error_at > ERROR_MIN_MS {
                self.action_error = None;
            }
        }
        if self.is_my_turn() && !was_my_turn {
            self.show_seat = true;
            self.bet_input = self.wager_bounds().map(|w| w.min.to_string()).unwrap_or_default();
            let to_call = self.to_call();
            self.announce = if to_call > 0 {
                format!("Your turn. {} to call.", money(to_call))
            } else {
                "Your turn. You can check.".to_string()
            };
        } else if turn != previous_turn && !self.is_my_turn() {
            if let Some(name) = turn.as_deref().and_then(|id| self.player_name(id)) {
                self.announce = format!("{} to act.", name);
            }
        }

        // On our way out (see `GameMsg::Leave`): our fold has been taken. If
        // it ended the hand and the server has already dealt the next one
        // with us first to act, fold that too before going.
        if self.leaving && self.leave_timer.is_some() && !self.leave_sent {
            if !(self.is_my_turn() && self.send_action("fold", None)) {
                ctx.link().send_message(GameMsg::DoLeave);
            }
        }

        // Idle table: restart the clock whenever who is seated changes.
        let mut ids: Vec<&str> = self.players.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        let idle_key = format!("{}|{}", self.game.is_none(), ids.join(","));
        if idle_key != self.idle_key {
            self.idle_key = idle_key;
            self.idle_since = now();
            // Someone came or went: a stuck finished hand may be restartable now.
            if self.restart_requested {
                self.restart_requested = false;
                self.finished_since = self.finished_since.map(|_| now());
            }
        }
    }

    /// Follow the chips that go into the hand.
    ///
    /// BACKEND WORKAROUND (brief defect 2, "pot resets every street"): the
    /// server's `pot` is only the sum of the bets of the current betting
    /// round and drops back to zero on every street, and nothing in a state
    /// says how much went in earlier. So the page adds up, per player, every
    /// decrease of their stack between two states of the same hand (plus the
    /// blinds already posted in the hand's first state). `hand_pot` shows the
    /// larger of this total and the server's figure, so a server that reports
    /// the whole pot is not double counted. Once the server's pot is
    /// cumulative, `contributed` is only needed for the leave dialog.
    fn track_chips(&mut self) {
        self.note_payouts();
        let Some(game) = self.game.clone() else {
            self.finish_hand();
            self.fresh_hand = false;
            self.last_chips = self.players.iter().map(|p| (p.id.clone(), p.chips)).collect();
            return;
        };
        let live = game.is_betting_round();
        let starting = self.fresh_hand || (!self.hand_open && live);
        if starting {
            // After a reconnect the hand on the table is often the one we
            // were already in: its header is in the history, so it is not
            // a new hand to count or announce.
            let header_key = format!("{:?}|{:?}", game.hand_number, game.dealer_id);
            let resumed = !self.fresh_hand && header_key == self.header_key;
            self.header_key = header_key;
            // Before the flop every chip in the pot is still in front of a
            // player, so the first state is the whole story even when the
            // `game_started` message was missed.
            self.pot_complete = self.fresh_hand || game.phase == "pre_flop";
            self.fresh_hand = false;
            self.hand_open = true;
            if resumed {
                self.contributed = self.players.iter().map(|p| (p.id.clone(), p.current_bet)).collect();
                self.last_chips = self.players.iter().map(|p| (p.id.clone(), p.chips)).collect();
                return;
            }
            self.hands_seen += 1;
            self.actions_seen = 0;
            self.auto_folded = None;
            self.result_seen = false;
            self.log_missing_payout();
            self.contributed = self.players.iter().map(|p| (p.id.clone(), p.current_bet)).collect();
            let name = |id: &Option<String>| {
                id.as_deref()
                    .and_then(|id| self.players.iter().find(|p| p.id == id))
                    .map(|p| p.username.clone())
            };
            let mut parts = Vec::new();
            if let Some(dealer) = name(&game.dealer_id) {
                parts.push(format!("dealer {}", dealer));
            }
            if let (Some(sb), Some(bb)) = (name(&game.small_blind_id), name(&game.big_blind_id)) {
                parts.push(format!("blinds {} and {}", sb, bb));
            }
            let text = self.hand_label().unwrap_or_else(|| "Hand in progress".to_string());
            let text = if parts.is_empty() { text } else { format!("{}: {}", text, parts.join(", ")) };
            self.push_log(LogKind::Hand, "", text);
            if self.pot_complete {
                self.announce = "New hand.".to_string();
            }
        } else if self.hand_open {
            for player in &self.players {
                if let Some(before) = self.last_chips.get(&player.id) {
                    if player.chips < *before {
                        *self.contributed.entry(player.id.clone()).or_insert(0) += before - player.chips;
                    }
                }
            }
        }
        self.last_chips = self.players.iter().map(|p| (p.id.clone(), p.chips)).collect();
        if !live {
            self.finish_hand();
        }
    }

    /// List community cards in the hand history as they appear. Counting
    /// cards rather than following the phase also covers boards that are
    /// run out in one go when everyone is all in.
    fn log_board(&mut self) {
        let cards = match &self.game {
            Some(game) => game.community_cards.clone(),
            None => {
                self.board_logged = 0;
                return;
            }
        };
        if cards.len() < self.board_logged {
            // A new hand's (shorter) board.
            self.board_logged = 0;
        }
        let short = |cards: &[CardDto]| cards.iter().map(CardDto::short).collect::<Vec<_>>().join(" ");
        for (name, start, end) in [("Flop", 0, 3), ("Turn", 3, 4), ("River", 4, 5)] {
            if self.board_logged == start && cards.len() >= end {
                let text = format!("{}: {}", name, short(&cards[start..end]));
                self.board_logged = end;
                self.announce = text.clone();
                self.system(text);
            }
        }
    }

    /// Say in the hand history who came, went, dropped out or came back,
    /// by comparing the new list of players with the one on screen.
    fn note_roster_changes(&mut self, players: &[PlayerDto]) {
        if !std::mem::replace(&mut self.roster_known, true) {
            return;
        }
        let my_id = self.my_id();
        let mut lines = Vec::new();
        let tournament = self.is_tournament();
        let out = |id: &str| self.event().map_or(false, |event| event.eliminated.iter().any(|e| e == id) || event.status.is_over());
        for old in self.players.iter().filter(|old| old.id != my_id) {
            match players.iter().find(|p| p.id == old.id) {
                // Eliminations are told with their place (`take_tournament`).
                None if tournament && out(&old.id) => {}
                None if tournament => lines.push(format!("{} was moved to another table", old.username)),
                Some(new) if tournament && old.is_active() && !new.is_active() => lines.push(format!(
                    "{} disconnected. Their blinds are still posted; the clock checks for them when it is free and folds when they face a bet.",
                    old.username
                )),
                None if old.chips <= 0 => lines.push(format!("{} is out of chips and left the table", old.username)),
                None => lines.push(format!("{} left the table", old.username)),
                Some(new) if old.is_active() && !new.is_active() => {
                    lines.push(format!("{} disconnected", old.username))
                }
                Some(new) if !old.is_active() && new.is_active() => {
                    lines.push(format!("{} reconnected", old.username))
                }
                Some(_) => {}
            }
        }
        for new in players.iter().filter(|p| p.id != my_id) {
            if !self.players.iter().any(|old| old.id == new.id) {
                lines.push(if tournament {
                    format!("{} was moved to this table", new.username)
                } else {
                    format!("{} sat down", new.username)
                });
            }
        }
        for line in lines {
            self.system(line);
        }
    }

    /// Close the books on the current hand, once.
    ///
    /// The backend's showdown is a stub: it does not compare hands, name a
    /// winner or pay out, and the chips that were bet are simply gone. The
    /// summary therefore states only what happened.
    fn finish_hand(&mut self) {
        if !std::mem::take(&mut self.hand_open) {
            return;
        }
        let remaining: Vec<String> = self
            .players
            .iter()
            .filter(|p| !p.is_folded && self.contributed.contains_key(&p.id))
            .map(|p| p.username.clone())
            .collect();
        if self.result_seen {
            // The server has already said how the hand ended.
            return;
        }
        let pot = self.hand_pot();
        let pot_text = if self.pot_is_exact() {
            format!("Pot {}", money(pot))
        } else {
            format!("Pot at least {}", money(pot))
        };
        let outcome = match remaining.as_slice() {
            [last] => format!("Hand over: everyone else folded, {} was the last player in.", last),
            [] => "Hand over.".to_string(),
            names => format!("Hand over at showdown between {}.", join_names(names)),
        };
        let note = format!("{} {}.", outcome, pot_text);
        self.announce = note.clone();
        self.hand_note = Some((note.clone(), now()));
        self.system(note);
        self.payout_note_due = true;
    }

    /// Show a hand result announced by the server.
    ///
    /// Today's backend never sends one (brief defect 3); this is here so a
    /// fixed backend's result is shown rather than dropped.
    fn show_hand_result(&mut self, result: HandResultDto) {
        // "Deduplicate events by game ID."
        if result.game_id.is_some() && result.game_id == self.last_result && !result.winners.is_empty() {
            return;
        }
        if !result.winners.is_empty() {
            self.last_result = result.game_id.clone();
        }
        self.result_seen = true;
        self.payout_note_due = false;
        for (id, cards) in &result.revealed {
            if *id != self.my_id() {
                self.revealed.insert(id.clone(), cards.clone());
            }
        }
        // The final board: when everyone is all in the server runs it out
        // inside this message, with no table state per street.
        if let Some(game) = &mut self.game {
            if result.community_cards.len() > game.community_cards.len() {
                game.community_cards = result.community_cards.clone();
            }
            if !result.winners.is_empty() {
                // The hand is over now, not when the next table state says
                // so a moment later: nobody is to act any more.
                game.phase = "finished".to_string();
                game.current_player = None;
                game.deadline = None;
            }
        }
        self.log_board();
        let board: Vec<CardDto> = self.game.as_ref().map(|g| g.community_cards.clone()).unwrap_or_default();
        let game_type = self.game_type().to_string();
        let shown_hand = |id: &str| {
            let cards = result.revealed.iter().find(|(shown, _)| shown == id).map(|(_, cards)| cards)?;
            if board.len() < 3 {
                return None;
            }
            hand_rank::describe_for(&game_type, cards, &board)
        };
        let mut lines: Vec<String> = result
            .winners
            .iter()
            .map(|winner| {
                let name = if winner.username.is_empty() {
                    self.player_name(&winner.player_id).unwrap_or_else(|| "A player".to_string())
                } else {
                    winner.username.clone()
                };
                let mut line = match winner.amount {
                    Some(amount) => format!("{} wins {}", name, money(amount)),
                    None => format!("{} wins the hand", name),
                };
                if let Some(hand) = winner.hand.clone().or_else(|| shown_hand(&winner.player_id)) {
                    line.push_str(&format!(" with {}", hand));
                }
                line
            })
            .collect();
        if !result.winners.is_empty() {
            self.payouts_seen = true;
        }
        if !result.winners.is_empty() {
            self.winners.clear();
            self.winners_at = now();
        }
        for winner in &result.winners {
            let id = if winner.player_id.is_empty() {
                self.players.iter().find(|p| p.username == winner.username).map(|p| p.id.clone())
            } else {
                Some(winner.player_id.clone())
            };
            if let Some(id) = id {
                self.winners.insert(id, winner.amount);
            }
        }
        if lines.is_empty() {
            lines.extend(result.message.clone());
        }
        if lines.is_empty() {
            // Only shown cards: the seats display them.
            return;
        }
        let mut note = format!("{}.", lines.join("; "));
        if let Some(pot) = result.pot.filter(|_| !result.winners.is_empty()) {
            note.push_str(&format!(" Pot {}.", money(pot)));
        }
        self.announce = note.clone();
        self.hand_note = Some((note.clone(), now()));
        self.system(note);
        self.log_pots(&result);
        if !result.winners.is_empty() {
            self.progress_hand_done();
        }
        // The record of a hand can be read by the players dealt into it.
        if let Some(game_id) = result.game_id.clone().filter(|_| !self.hole_cards.is_empty() && self.tourney.watch.is_none()) {
            self.push_log(LogKind::HandLink, "", game_id);
        }
        self.note_own_bust(&result);
    }

    /// The server gives up the seat of a player who lost their last chips
    /// as soon as the hand ends, and from then on sends that player nothing
    /// more: no table state, no notice. So work it out from the result: we
    /// had no chips left and were paid nothing. From here the table is
    /// followed through lookups (see `tick`), and the controls offer a new
    /// buy-in.
    fn note_own_bust(&mut self, result: &HandResultDto) {
        let my_id = self.my_id();
        let Some(me) = self.me() else { return };
        let paid: i64 = result
            .winners
            .iter()
            .filter(|winner| winner.player_id == my_id)
            .filter_map(|winner| winner.amount)
            .chain(result.refunds.iter().filter(|(id, _)| *id == my_id).map(|(_, amount)| *amount))
            .sum();
        if !self.modern || me.chips > 0 || paid > 0 || result.winners.is_empty() || self.sat_out.is_some() {
            return;
        }
        if self.is_tournament() {
            // Out of the event; the next state says in which place.
            return;
        }
        let seat = Some(me.position);
        // Show the stacks as the result leaves them.
        for player in &mut self.players {
            let won: i64 = result
                .winners
                .iter()
                .filter(|winner| winner.player_id == player.id)
                .filter_map(|winner| winner.amount)
                .chain(result.refunds.iter().filter(|(id, _)| *id == player.id).map(|(_, amount)| *amount))
                .sum();
            player.chips += won;
            player.current_bet = 0;
        }
        self.players.retain(|player| player.id != my_id);
        self.last_chips = self.players.iter().map(|p| (p.id.clone(), p.chips)).collect();
        self.sat_out = Some(SatOut { chips: 0, seat, why: Away::Bust });
        self.rebuy_input = self.buy_in_for(0).to_string();
        self.socket = None;
        self.connected = false;
        self.finish_hand();
        self.system("You are out of chips and the server gave up your seat");
        self.announce = "You are out of chips.".to_string();
    }

    /// Hand-history lines for what a single "X wins" line does not say:
    /// each pot when there are side pots, the hands shown by players who
    /// did not win, and uncalled bets handed back.
    fn log_pots(&mut self, result: &HandResultDto) {
        let name = |page: &Self, id: &str| page.player_name(id).unwrap_or_else(|| "A player".to_string());
        if result.pots.len() > 1 {
            for (index, pot) in result.pots.iter().enumerate() {
                let label = if index == 0 { "Main pot".to_string() } else { format!("Side pot {}", index) };
                let awards: Vec<String> = pot
                    .awards
                    .iter()
                    .map(|(id, amount)| format!("{} {}", name(self, id), money(*amount)))
                    .collect();
                let text = if awards.is_empty() {
                    format!("{} {}", label, money(pot.amount))
                } else {
                    format!("{} {}: {}", label, money(pot.amount), awards.join(", "))
                };
                self.system(text);
            }
        }
        let board: Vec<CardDto> = self.game.as_ref().map(|g| g.community_cards.clone()).unwrap_or_default();
        for (id, cards) in &result.revealed {
            if result.winners.iter().any(|winner| winner.player_id == *id) {
                continue;
            }
            let shown = cards.iter().map(CardDto::short).collect::<Vec<_>>().join(" ");
            let text = match hand_rank::describe_for(self.game_type(), cards, &board).filter(|_| board.len() >= 3) {
                Some(hand) => format!("{} shows {} ({})", name(self, id), shown, hand),
                None => format!("{} shows {}", name(self, id), shown),
            };
            self.system(text);
        }
        for (id, amount) in &result.refunds {
            let text = format!("{} gets an uncalled {} back", name(self, id), money(*amount));
            self.system(text);
        }
    }

    /// Spot the server paying out: a stack that grew between two states.
    /// (A rebuy does not look like this: the player leaves the list first.)
    fn note_payouts(&mut self) {
        let grew: Vec<(String, i64)> = self
            .players
            .iter()
            .filter_map(|p| {
                let before = *self.last_chips.get(&p.id)?;
                (p.chips > before).then(|| (p.username.clone(), p.chips - before))
            })
            .collect();
        if grew.is_empty() {
            return;
        }
        self.payouts_seen = true;
        self.payout_note_due = false;
        // In the first state of a hand the blinds are already taken off, so
        // the difference is not the amount paid.
        if !self.fresh_hand && !self.result_seen {
            for (name, amount) in grew {
                self.system(format!("{} collects {}", name, money(amount)));
            }
        }
    }

    /// BACKEND WORKAROUND (brief defect 3, "showdown is a stub"): there is
    /// nothing to work around, only something to be honest about. When a hand
    /// ended and the server neither announced a result nor added chips to
    /// anyone's stack, say once in the hand history that it does not pay out.
    /// Never shown once a payout or a result has been seen.
    fn log_missing_payout(&mut self) {
        if std::mem::take(&mut self.payout_note_due) && !self.payouts_seen && !self.payout_note_logged {
            self.payout_note_logged = true;
            self.system("This server did not name a winner or pay out the last pot: chips that were bet were not returned to anyone.");
        }
    }

    /// BACKEND WORKAROUND (not in the brief: "a reconnected player stays
    /// 'disconnected'"). The server keeps the status "disconnected" after a
    /// reconnect and then rejects the player's actions ("Player not active
    /// in game"). See `websocket_service::bounce_presence` for how the status
    /// is restored. Only for the older backend (see the guard below).
    fn workaround_restore_presence(&mut self, ctx: &Context<Self>) {
        // Never on the newer backend: there a second connection closes the
        // first, so the repair itself would disconnect us. `repair_attempts`
        // starts again only once the table has shown us as present, and
        // `repairs_total` bounds the repairs of one page for good, so this
        // cannot loop whatever the server answers.
        if self.modern
            || self.repairing
            || self.repair_attempts >= MAX_REPAIR_ATTEMPTS
            || self.repairs_total >= MAX_REPAIRS_TOTAL
            || self.socket.is_none()
        {
            return;
        }
        note_workaround("restore_presence");
        self.repairing = true;
        self.repair_attempts += 1;
        self.repairs_total += 1;
        websocket_service::bounce_presence(&ctx.props().room_id, ctx.link().callback(|_| GameMsg::Bounced));
    }

    /// Once a second: keep the turn clock moving and run the backend
    /// workarounds that depend on time passing.
    fn tick(&mut self, ctx: &Context<Self>) -> bool {
        if self.stage != Stage::Live {
            return false;
        }
        self.tournament_tick(ctx);
        let now = now();
        if self.action_sent_at.map_or(false, |at| now - at >= 3_000.0) {
            // The table never answered our action. It may still have been
            // played, so it is not sent again: fetch the table as it is
            // and let the player decide.
            self.drop_pending_action();
            self.request_sync();
        }
        if self.action_note.map_or(false, |(_, since)| now - since > 8_000.0 && !self.is_my_turn()) {
            self.action_note = None;
        }
        if let Some(at) = self.resume_probe_at {
            if self.last_frame_at > at {
                self.resume_probe_at = None;
            } else if now - at > RESUME_PROBE_MS && self.connected && !self.leaving {
                // Nothing came back after returning to the tab: the
                // connection died while the page was in the background.
                self.resume_probe_at = None;
                self.socket = None;
                self.connected = false;
                self.verified = false;
                self.drop_pending_action();
                self.clear_stand();
                self.system("Connection to the table lost while the page was in the background; reconnecting");
                self.reconnects = 0;
                self.schedule_reconnect(ctx);
                return true;
            }
        }
        if self.sat_out.is_some() && self.socket.is_none() && !self.rest_joining && !self.leaving && !self.replaced {
            // Watching without a seat: the table socket is closed to us, so
            // look the table up every few seconds instead.
            self.watch_ticks += 1;
            if self.watch_ticks % WATCH_POLL_TICKS == 0 {
                self.load_table(ctx);
            }
        }
        if self.connected && !self.leaving && !self.hidden && self.last_ack.map_or(false, |at| now - at > HEARTBEAT_DEAD_MS) {
            // The table used to answer our heartbeats and has stopped:
            // the connection is dead although the browser has not said so.
            self.socket = None;
            self.connected = false;
            self.verified = false;
            self.drop_pending_action();
            self.clear_stand();
            self.system("Connection to the table lost; reconnecting");
            self.schedule_reconnect(ctx);
            return true;
        }
        let mut redraw = self.betting_game().is_some() || self.game.is_none() || self.finished_since.is_some();
        if let Some(until) = self.chat_retry_at {
            // The seconds in the chat note count down.
            if now >= until {
                self.chat_retry_at = None;
                if self.chat_blocked == Some(ChatNote::RateLimited) {
                    self.chat_blocked = None;
                }
            }
            redraw = true;
        }
        if self.hand_note.as_ref().map_or(false, |(_, since)| now - since > HAND_NOTE_MS) {
            self.hand_note = None;
            redraw = true;
        }
        if !self.winners.is_empty() && now - self.winners_at > WINNER_MS {
            self.winners.clear();
            redraw = true;
        }
        if self.connected && !self.leaving && !self.repairing && std::mem::take(&mut self.resync_wanted) {
            // The server announces that a player connected, disconnected or
            // was removed, but does not always send the table state that
            // goes with it (a seat given up after 30 seconds, for one).
            self.request_sync();
        }
        if self.connected && !self.verified && !self.leaving && self.proof_timer.is_none() && self.is_my_turn() && now - self.proof_asked_at > 2_000.0 {
            // Our turn on a connection that has not proved the seat (its
            // last full state came before we were seated, say): ask for
            // a full state now rather than let the turn run out.
            self.proof_asked_at = now;
            self.synced_version = None;
            self.request_sync();
        }
        if !self.connected || self.leaving || self.stand.is_some() || self.sat_out.is_some() || self.repairing {
            return redraw;
        }
        let Some(me) = self.me().cloned() else { return redraw };
        if self.workaround_check_all_in(&me) {
            return true;
        }
        if self.modern {
            // The newer backend deals, restarts and keeps players who sat
            // down mid-hand out of the betting by itself; the workarounds
            // below are for the older one and would only get in its way.
            return redraw;
        }
        let acted = match &self.game {
            None => self.workaround_deal_idle_table(ctx, &me, now),
            Some(game) if !game.is_betting_round() => {
                self.reseat_attempts = 0;
                self.workaround_restart_finished_hand(&me, now)
            }
            Some(_) => {
                self.reseat_attempts = 0;
                self.workaround_fold_cardless_turn(&me, now)
            }
        };
        redraw || acted
    }

    /// BACKEND WORKAROUND ("an all-in player is still asked to act").
    ///
    /// A player with no chips left has nothing to decide, but the server
    /// puts them in the betting order anyway and waits for a check on every
    /// street. Send that check for them, once per turn. A backend that skips
    /// all-in players never makes it our turn with an empty stack, so this
    /// never runs there.
    fn workaround_check_all_in(&mut self, me: &PlayerDto) -> bool {
        // (The newer backend runs an all-in hand out by itself, and nothing
        // is ever sent there that the player did not choose.)
        if self.modern
            || !self.is_my_turn()
            || me.chips > 0
            || self.to_call() > 0
            || self.hole_cards.is_empty()
            || self.action_pending
            || self.auto_checked == self.turn_key
        {
            return false;
        }
        if !self.send_action("check", None) {
            return false;
        }
        note_workaround("check_all_in");
        self.auto_checked = self.turn_key.clone();
        true
    }

    /// BACKEND WORKAROUND (brief defect 1, "a hand is only dealt when someone
    /// sits down").
    ///
    /// The backend only deals at the moment a player sits down while at least
    /// two seated players with chips are connected, and a player who sat down
    /// through the REST join is not connected yet at that moment. So a table
    /// can sit idle with everyone ready. One player standing up and sitting
    /// straight back down over the socket triggers the deal.
    ///
    /// It only fires when the table really is idle: no hand at all, at least
    /// two connected players with chips, and nothing changed for
    /// `DEAL_DELAY_MS`. A backend that deals by itself produces a hand within
    /// that time and this never runs. The player in the highest seat goes
    /// first; each player below waits `DEAL_STAGGER_MS` longer, so they only
    /// act if the one above did not. Gives up after `MAX_RESEAT_ATTEMPTS`
    /// and tells the player (`idle_text`).
    fn workaround_deal_idle_table(&mut self, ctx: &Context<Self>, me: &PlayerDto, now: f64) -> bool {
        if self.game.is_some()
            || !(me.is_active() && me.chips > 0)
            || self.eligible_players().count() < 2
            || self.reseat_attempts >= MAX_RESEAT_ATTEMPTS
        {
            return false;
        }
        let above = self.eligible_players().filter(|p| p.position > me.position).count();
        if now - self.idle_since < DEAL_DELAY_MS + above as f64 * DEAL_STAGGER_MS {
            return false;
        }
        note_workaround("deal_idle_table");
        self.reseat_attempts += 1;
        self.idle_since = now;
        self.request_stand(ctx, StandReason::Redeal);
        true
    }

    /// BACKEND WORKAROUND (not in the brief: "table stays in phase
    /// 'finished'").
    ///
    /// The backend's restart after a hand fires once, two seconds after the
    /// hand ended. If there were not two players at that moment the table
    /// keeps its finished hand for good, even after someone joins, because
    /// joining only deals when there is no hand object at all. Any accepted
    /// action makes the server start the next hand, and a fold in a finished
    /// hand costs nothing, so the player the server still considers "to act"
    /// sends one, once, after `FINISHED_GRACE_MS`. A backend that restarts by
    /// itself leaves the finished phase before that and this never runs.
    fn workaround_restart_finished_hand(&mut self, me: &PlayerDto, now: f64) -> bool {
        let Some(game) = &self.game else { return false };
        let stale = self.finished_since.map_or(false, |since| now - since > FINISHED_GRACE_MS);
        if !stale
            || self.restart_requested
            || self.eligible_players().count() < 2
            || !me.is_active()
            || game.current_player.as_deref() != Some(me.id.as_str())
        {
            return false;
        }
        if !self.send_action("fold", None) {
            return false;
        }
        note_workaround("restart_finished_hand");
        self.restart_requested = true;
        self.restart_fold_sent = true;
        true
    }

    /// BACKEND WORKAROUND (not in the brief: "players who sit down mid-hand
    /// are put in the betting order").
    ///
    /// The backend adds anyone who sits down during a hand to the players it
    /// waits on, although they were dealt no cards, and the hand stops at
    /// their turn. Folding is the only thing that lets the others carry on,
    /// so when it is our turn, the server has told us our cards
    /// (`request_state_sync` answered) and we hold none, fold. A backend that
    /// keeps new players out of the hand never makes it our turn here.
    fn workaround_fold_cardless_turn(&mut self, me: &PlayerDto, now: f64) -> bool {
        let waited = self.synced_at.map_or(false, |at| now - at > NO_CARDS_GRACE_MS)
            && now - self.turn_since > NO_CARDS_GRACE_MS;
        if !self.is_my_turn()
            || !self.hole_cards.is_empty()
            || !waited
            || !me.is_active()
            || self.action_pending
            || self.auto_folded == Some(self.hands_seen)
        {
            return false;
        }
        if !self.send_action("fold", None) {
            return false;
        }
        note_workaround("fold_cardless_turn");
        self.auto_folded = Some(self.hands_seen);
        self.system("You sat down during this hand and hold no cards, so you were folded out of it. You will be dealt in next hand.");
        true
    }
}
