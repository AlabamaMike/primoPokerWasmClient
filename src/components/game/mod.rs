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
// restoring our status after a reconnect), `track_chips` (the pot),
// `log_missing_payout` (no showdown result) and `stall_reason` (hands that
// can no longer continue). Each says which defect it covers and why it stays
// inert once the backend is fixed, so it can be deleted later.
mod hand_rank;
mod view;

use std::collections::HashMap;

use gloo_events::EventListener;
use gloo_timers::callback::{Interval, Timeout};
use serde_json::json;
use wasm_bindgen::JsCast;
use yew::prelude::*;
use yew_router::scope_ext::RouterScopeExt;

use crate::services::protocol::{
    CardDto, GameStateDto, HandResultDto, PlayerDto, TableConfig, TableEvent, TableSnapshot,
};
use crate::services::websocket_service::{self, TableSocket};
use crate::services::{auth_service, table_service};
use crate::types::{AppRoute, PokerError, User};

const MAX_RECONNECTS: u32 = 5;
const MAX_RESEAT_ATTEMPTS: u8 = 3;
const MAX_REPAIR_ATTEMPTS: u8 = 3;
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
const HAND_NOTE_MS: f64 = 9000.0;
/// How long a winner's seat stays highlighted.
const WINNER_MS: f64 = 6000.0;

fn now() -> f64 {
    js_sys::Date::now()
}

pub(crate) fn money(amount: i64) -> String {
    if amount < 0 {
        format!("-${}", -amount)
    } else {
        format!("${}", amount)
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
}

#[derive(Clone, PartialEq)]
enum LogKind {
    Action,
    System,
    /// Start of a hand; rendered as a separator.
    Hand,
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

/// Our stack and seat while we watch without a seat.
#[derive(Clone, Copy, PartialEq)]
struct SatOut {
    chips: i64,
    seat: Option<i64>,
}

/// Limits for a bet or raise, as totals in front of the player this round.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Wager {
    pub min: i64,
    pub max: i64,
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
    /// An action was sent and the table has not answered yet.
    action_pending: bool,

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
}

pub enum GameMsg {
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
    SitIn,
    SetRebuy(String),
    Rebuy,
    RetryDeal,
    Bounced,
    Resync,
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
            action_pending: false,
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
            revealed: HashMap::new(),
            winners: HashMap::new(),
            winners_at: 0.0,
            result_seen: false,
            payouts_seen: false,
            payout_note_due: false,
            payout_note_logged: false,
            stand: None,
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
        };
        if page.user.is_some() {
            page.load_table(ctx);
        } else if let Some(navigator) = ctx.link().navigator() {
            navigator.push(&AppRoute::Login);
        }
        page
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            GameMsg::Loaded(Ok(Some(snapshot))) => {
                table_service::remember_table(&ctx.props().room_id);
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
                self.players = snapshot.players;
                if self.my_seat().is_some() {
                    self.stage = Stage::Live;
                    self.open_socket(ctx);
                } else {
                    self.stage = Stage::BuyIn;
                }
                true
            }
            GameMsg::Loaded(Ok(None)) => {
                table_service::forget_table(&ctx.props().room_id);
                self.stage = Stage::NotFound;
                true
            }
            GameMsg::Loaded(Err(error)) => {
                if self.stage == Stage::Live {
                    // A reload during reconnection failed; keep trying.
                    self.schedule_reconnect(ctx);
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
            GameMsg::SubmitBuyIn => {
                let Some(config) = &self.config else { return false };
                let amount = self.buy_in.trim().parse::<i64>().unwrap_or(-1);
                if amount < config.min_buy_in || amount > config.max_buy_in {
                    self.error = Some(format!(
                        "Buy-in must be a whole number between {} and {}",
                        money(config.min_buy_in),
                        money(config.max_buy_in)
                    ));
                    return true;
                }
                self.error = None;
                self.stage = Stage::Joining;
                let table_id = ctx.props().room_id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = table_service::join_table(&table_id, amount).await;
                    link.send_message(GameMsg::Joined(result.map_err(error_text)));
                });
                true
            }
            GameMsg::Joined(Ok(())) => {
                if std::mem::take(&mut self.rest_rebuy) {
                    self.system("You rebought and sat down again");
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
                self.chat_input = value.chars().take(CHAT_MAX_LEN).collect();
                true
            }
            GameMsg::SendChat => {
                let message = self.chat_input.trim().to_string();
                if message.is_empty() || self.me().is_none() {
                    return false;
                }
                if let (Some(socket), Some(user)) = (&self.socket, &self.user) {
                    socket.send(
                        "chat_message",
                        json!({ "playerId": user.id.to_string(), "message": message }),
                    );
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
            GameMsg::AskLeave => {
                if self.in_live_hand() {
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
                    self.send_action("fold", None);
                    let link = ctx.link().clone();
                    self.leave_timer = Some(Timeout::new(2_000, move || link.send_message(GameMsg::DoLeave)));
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
                // The socket stays open until the leave has gone through:
                // the server only tells the other players about a change of
                // seats when a socket closes, so closing it afterwards is
                // what makes our seat disappear on their screens.
                let table_id = ctx.props().room_id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // Not being seated any more is fine; leave either way.
                    let _ = table_service::leave_table(&table_id).await;
                    link.send_message(GameMsg::Left);
                });
                true
            }
            GameMsg::Left => {
                self.socket = None;
                self.connected = false;
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Lobby);
                }
                false
            }
            GameMsg::DismissError => {
                self.error = None;
                true
            }
            GameMsg::Tick => self.tick(ctx),
            GameMsg::Key(key) => self.handle_key(ctx, &key),
            GameMsg::SitOut => {
                if !self.can_stand() || self.stand.is_some() {
                    return false;
                }
                self.request_stand(StandReason::SitOut);
                true
            }
            GameMsg::SitIn => {
                let Some(sat_out) = self.sat_out else { return false };
                if sat_out.chips <= 0 || self.stand.is_some() {
                    return false;
                }
                self.send_join(sat_out.chips, sat_out.seat);
                true
            }
            GameMsg::SetRebuy(value) => {
                self.rebuy_input = value;
                true
            }
            GameMsg::Rebuy => {
                let Some(amount) = self.rebuy_amount() else { return false };
                if self.stand.is_some() {
                    return false;
                }
                if let Some(sat_out) = self.sat_out {
                    self.send_join(amount, sat_out.seat);
                } else if self.can_stand() {
                    self.request_stand(StandReason::Rebuy(amount));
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
            GameMsg::Resync => {
                self.repair_timer = None;
                self.repairing = false;
                if let Some(socket) = &self.socket {
                    socket.send("request_state_sync", json!({ "playerId": self.my_id() }));
                }
                true
            }
        }
    }

    fn changed(&mut self, ctx: &Context<Self>, old_props: &Self::Properties) -> bool {
        if ctx.props().room_id != old_props.room_id {
            self.abandon_seat(&old_props.room_id);
            self.socket = None;
            self.connected = false;
            self.players.clear();
            self.game = None;
            self.hole_cards.clear();
            self.log.clear();
            self.chat.clear();
            self.stand = None;
            self.sat_out = None;
            self.hand_open = false;
            self.fresh_hand = false;
            self.contributed.clear();
            self.last_chips.clear();
            self.hand_note = None;
            self.error = None;
            self.action_error = None;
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

    /// The backend rejects a call for more chips than the player has; there
    /// is no all-in call for less.
    fn can_call(&self) -> bool {
        let to_call = self.to_call();
        to_call > 0 && self.me().map_or(false, |me| me.chips >= to_call)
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
        let max = me.current_bet + me.chips;
        if me.chips <= 0 || max <= game.current_bet {
            return None;
        }
        Some(Wager {
            min: (game.current_bet + big_blind).min(max),
            max,
            my_bet: me.current_bet,
            opening: game.current_bet == 0,
        })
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
                Some(game) => me.is_folded || game.phase == "showdown",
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
        wasm_bindgen_futures::spawn_local(async move {
            let _ = table_service::leave_table(&table_id).await;
            drop(socket);
            let result = table_service::join_table(&table_id, amount).await;
            link.send_message(GameMsg::Joined(result.map_err(error_text)));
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
        self.synced_at = None;
        self.repairing = false;
        self.repair_timer = None;
        match TableSocket::connect(
            &ctx.props().room_id,
            &self.my_id(),
            ctx.link().callback(GameMsg::Event),
        ) {
            Ok(socket) => self.socket = Some(socket),
            Err(error) => self.error = Some(error_text(error)),
        }
    }

    fn schedule_reconnect(&mut self, ctx: &Context<Self>) {
        if self.reconnects >= MAX_RECONNECTS {
            self.error = Some("Lost connection to the table. Reload the page to try again.".to_string());
            return;
        }
        self.reconnects += 1;
        let link = ctx.link().clone();
        let delay = 1_000 * self.reconnects.min(4);
        self.retry = Some(Timeout::new(delay, move || link.send_message(GameMsg::Reconnect)));
    }

    fn send_action(&mut self, action: &str, amount: Option<i64>) {
        if let Some(socket) = &self.socket {
            socket.send("player_action", json!({ "action": action, "amount": amount }));
            self.action_pending = true;
            self.action_error = None;
        }
    }

    fn request_stand(&mut self, reason: StandReason) {
        if let Some(socket) = &self.socket {
            socket.send("stand_up", json!({ "playerId": self.my_id() }));
            self.stand = Some(Stand::Leaving(reason));
            self.action_error = None;
        }
    }

    fn send_join(&mut self, chips: i64, seat: Option<i64>) {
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
        if self.stage != Stage::Live || self.leaving {
            return;
        }
        if self.is_my_turn() && self.connected {
            self.send_action("fold", None);
        }
        // Close the socket only after the leave (see `GameMsg::DoLeave`).
        let socket = self.socket.take();
        let table_id = table_id.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = table_service::leave_table(&table_id).await;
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
        match event {
            TableEvent::Connected => {
                let reconnected = self.reconnects > 0 || self.hand_open;
                self.connected = true;
                self.reconnects = 0;
                self.repair_attempts = 0;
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
                if let Some(socket) = &self.socket {
                    socket.send("request_state_sync", json!({ "playerId": self.my_id() }));
                }
            }
            TableEvent::TableState { players, game } => self.apply_state(ctx, players, game),
            TableEvent::Synced { players, mut game } => {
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
            }
            TableEvent::GameStarted => {
                self.finish_hand();
                self.hole_cards.clear();
                self.revealed.clear();
                // `winners` stays: the next hand can start within a second,
                // and `tick` clears the highlight after `WINNER_MS`.
                self.fresh_hand = true;
            }
            TableEvent::HoleCards(cards) => self.hole_cards = cards,
            TableEvent::PlayerActed { player_id, username, action, amount } => {
                self.actions_seen += 1;
                let text = self.describe_action(&player_id, &action, amount.unwrap_or(0));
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
            TableEvent::StoodUp { chip_count, seat_index } => match self.stand.take() {
                Some(Stand::Leaving(StandReason::Redeal)) => self.send_join(chip_count, seat_index),
                Some(Stand::Leaving(StandReason::Rebuy(amount))) => {
                    self.system(format!("You rebought for {}", money(amount)));
                    self.send_join(amount, seat_index);
                }
                _ => {
                    self.sat_out = Some(SatOut { chips: chip_count, seat: seat_index });
                    self.hole_cards.clear();
                    self.system("You are sitting out");
                }
            },
            TableEvent::Seated => {
                if self.sat_out.take().is_some() {
                    self.system("You sat back down");
                }
                self.stand = None;
            }
            TableEvent::RosterChanged => {
                self.resync_wanted = true;
                return false;
            }
            TableEvent::ActionAccepted => {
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
            TableEvent::Error(error) => {
                self.action_pending = false;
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
                        self.sat_out = Some(SatOut { chips, seat: None });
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
            }
            TableEvent::Closed(_, _) => {
                self.connected = false;
                self.socket = None;
                self.action_pending = false;
                self.stand = None;
                if self.leaving {
                    return false;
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
        match action {
            "fold" => "folds".to_string(),
            "check" => "checks".to_string(),
            "call" => format!("calls {}", money((table_bet - in_front).max(0))),
            "bet" | "raise" if table_bet == 0 => format!("bets {}", money(amount)),
            "bet" | "raise" => format!("raises to {}", money(in_front + amount)),
            other => other.to_string(),
        }
    }

    /// Take in a full table state from the server.
    fn apply_state(&mut self, ctx: &Context<Self>, players: Vec<PlayerDto>, game: Option<GameStateDto>) {
        let was_my_turn = self.is_my_turn();
        let was_seated = self.me().is_some();
        let previous_turn = self.betting_game().and_then(|g| g.current_player.clone());

        self.players = players;
        self.game = game;
        self.action_pending = false;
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
        if phase != self.last_phase {
            self.announce_phase(&phase);
            self.restart_requested = false;
            self.finished_since = matches!(phase.as_str(), "showdown" | "finished").then(now);
            self.last_phase = phase;
        }
        if self.game.is_none() {
            self.hole_cards.clear();
        }

        // Seat.
        match self.me() {
            Some(me) => {
                if !me.is_active() && self.connected {
                    self.workaround_restore_presence(ctx);
                }
            }
            None if self.stand.is_none() && self.sat_out.is_none() && !self.leaving => {
                // We are connected but no longer seated.
                self.stage = Stage::BuyIn;
                self.socket = None;
                self.connected = false;
                self.hole_cards.clear();
                if was_seated {
                    self.error = Some(
                        "You are no longer seated at this table. The server gives a seat up about 30 seconds after its player disconnects.".to_string(),
                    );
                }
            }
            None => {}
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
            if self.is_my_turn() {
                self.send_action("fold", None);
            } else {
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
            // Before the flop every chip in the pot is still in front of a
            // player, so the first state is the whole story even when the
            // `game_started` message was missed.
            self.pot_complete = self.fresh_hand || game.phase == "pre_flop";
            self.fresh_hand = false;
            self.hand_open = true;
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
            let text = if self.pot_complete {
                format!("Hand {}", self.hands_seen)
            } else {
                "Hand in progress".to_string()
            };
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

    /// Log a street change.
    fn announce_phase(&mut self, phase: &str) {
        let Some(game) = &self.game else { return };
        let cards = &game.community_cards;
        let shown = |range: std::ops::Range<usize>| {
            cards
                .get(range)
                .map(|cards| cards.iter().map(CardDto::short).collect::<Vec<_>>().join(" "))
                .unwrap_or_default()
        };
        let text = match phase {
            "flop" if cards.len() >= 3 => format!("Flop: {}", shown(0..3)),
            "turn" if cards.len() >= 4 => format!("Turn: {}", shown(3..4)),
            "river" if cards.len() >= 5 => format!("River: {}", shown(4..5)),
            _ => return,
        };
        self.announce = text.clone();
        self.system(text);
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
        self.result_seen = true;
        self.payout_note_due = false;
        for (id, cards) in &result.revealed {
            if *id != self.my_id() {
                self.revealed.insert(id.clone(), cards.clone());
            }
        }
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
                if let Some(hand) = &winner.hand {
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
    /// is restored. A backend that restores it on reconnect never reports us
    /// as disconnected while we are connected, so this never runs.
    fn workaround_restore_presence(&mut self, ctx: &Context<Self>) {
        if self.repairing || self.repair_attempts >= MAX_REPAIR_ATTEMPTS || self.socket.is_none() {
            return;
        }
        note_workaround("restore_presence");
        self.repairing = true;
        self.repair_attempts += 1;
        websocket_service::bounce_presence(&ctx.props().room_id, ctx.link().callback(|_| GameMsg::Bounced));
    }

    /// Once a second: keep the turn clock moving and run the backend
    /// workarounds that depend on time passing.
    fn tick(&mut self, _ctx: &Context<Self>) -> bool {
        if self.stage != Stage::Live {
            return false;
        }
        let now = now();
        let mut redraw = self.betting_game().is_some() || self.game.is_none() || self.finished_since.is_some();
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
            if let Some(socket) = &self.socket {
                socket.send("request_state_sync", json!({ "playerId": self.my_id() }));
            }
        }
        if !self.connected || self.leaving || self.stand.is_some() || self.sat_out.is_some() || self.repairing {
            return redraw;
        }
        let Some(me) = self.me().cloned() else { return redraw };
        let acted = match &self.game {
            None => self.workaround_deal_idle_table(&me, now),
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
    fn workaround_deal_idle_table(&mut self, me: &PlayerDto, now: f64) -> bool {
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
        self.request_stand(StandReason::Redeal);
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
        note_workaround("restart_finished_hand");
        self.restart_requested = true;
        self.restart_fold_sent = true;
        self.send_action("fold", None);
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
        note_workaround("fold_cardless_turn");
        self.auto_folded = Some(self.hands_seen);
        self.send_action("fold", None);
        self.system("You sat down during this hand and hold no cards, so you were folded out of it. You will be dealt in next hand.");
        true
    }
}
