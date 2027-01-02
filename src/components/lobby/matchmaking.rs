// The lobby's matchmaking panel: Quick Seat, the queue (a table's waitlist,
// general interest, scheduled requests), the ticket with its offer
// countdown, Accept and Cancel, and recovery of an unconfirmed result.
//
// Money rules kept here (the service keeps its own):
// * Quick Seat and Accept take wallet chips. Both are sent only from a
//   dialog that states the exact amount, on a button that repeats it.
// * A result that is not known never leads to another buy-in: the panel
//   shows what is unresolved and offers "Check again" (a read) and, for
//   this browser's own request, sending the SAME request again.
// * Refreshing (timer, notification, return to the tab) only reads.
use gloo_timers::callback::{Interval, Timeout};
use wasm_bindgen::JsValue;
use yew::prelude::*;

use super::controls::{focus_node, input_value, LobbySelect};
use super::lobby_data::format_chips;
use crate::components::tournaments::util::local_time;
use crate::services::matchmaking_service::{
    self as matchmaking, clock, describe, Blocked, MatchError, MatchErrorKind, MatchState, Receipt, SeatRead, SeatState, Status, Terms, Ticket, TicketState,
};
use crate::services::{api, status_service};

/// How often the status is read while a ticket is open (seconds).
const TICKET_REFRESH_SECONDS: f64 = 15.0;
/// How long a finished attempt stays mentioned (milliseconds, server clock).
const RECENT_MS: f64 = 10.0 * 60_000.0;
/// The shortest time between two status reads caused by refresh events.
const REFRESH_GAP_MS: f64 = 1_500.0;
/// While the server answers `unknown` for the seat: how often it is read
/// again by itself, and how far apart. After that the player decides.
const SEAT_RETRIES: u8 = 3;
const SEAT_RETRY_MS: f64 = 5_000.0;

/// The live seat at the table of the last match: the newest answer kept for
/// that table (the table page reads it too), else the one in this status.
fn live_seat(status: &Status) -> Option<SeatRead> {
    let last = status.last_match.as_ref()?;
    matchmaking::seat_at(&last.table_id).or_else(|| {
        let seat = status.current_seat.clone().filter(|seat| seat.table_id == last.table_id)?;
        Some(SeatRead { seat, server_time: status.server_time, received_at: status.received_at })
    })
}

fn seat_word(state: SeatState) -> &'static str {
    match state {
        SeatState::AwaitingArrival => "awaiting_arrival",
        SeatState::Seated => "seated",
        SeatState::Disconnected => "disconnected",
        SeatState::Absent => "absent",
        SeatState::Unknown => "unknown",
    }
}

/// A full table whose waitlist the player asked to join.
#[derive(Clone, PartialEq, Debug)]
pub struct WaitlistTarget {
    pub id: String,
    pub name: String,
    pub min_buy_in: i64,
    pub max_buy_in: i64,
    /// "No-limit Texas Hold'em · blinds 1/2 · 6 seats".
    pub rules: String,
}

/// What the cards need to know about the player's ticket.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct TicketMark {
    pub table_id: Option<String>,
    pub offered: bool,
    pub position: Option<u32>,
}

#[derive(Properties, PartialEq)]
pub struct MatchPanelProps {
    /// `i64::MAX` when the wallet could not be read.
    pub bankroll: i64,
    /// The name of a listed table, by id.
    pub table_name: Callback<String, Option<String>>,
    /// Whether the player sits at this table, as far as the lobby knows
    /// (`None` when the table is not in its lists).
    pub seated_at: Callback<String, Option<bool>>,
    /// Set (with a new `waitlist_seq`) when a card's waitlist button is pressed.
    #[prop_or_default]
    pub waitlist: Option<WaitlistTarget>,
    #[prop_or_default]
    pub waitlist_seq: u32,
    /// Open this table; its seat is already funded.
    pub on_open_table: Callback<String>,
    /// Seats or chips may have changed: read the list and the wallet again.
    pub on_changed: Callback<()>,
    /// The ticket changed (for the cards).
    #[prop_or_default]
    pub on_ticket: Callback<Option<TicketMark>>,
    /// Quick Seat found nobody to sit with: the player chose to open a table.
    #[prop_or_default]
    pub on_create_table: Callback<()>,
    /// Why a new table cannot be created right now, if it cannot.
    #[prop_or_default]
    pub create_blocked: Option<&'static str>,
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Quick,
    /// General interest, optionally scheduled.
    Queue,
    Waitlist(WaitlistTarget),
    Accept(Ticket),
}

#[derive(Clone, Copy, PartialEq)]
enum Busy {
    Quick,
    Queue,
    Accept,
    Cancel,
    Resend,
    Check,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Field {
    Game,
    Betting,
    SmallBlind,
    BigBlind,
    Seats,
    BuyIn,
    When,
    StartsAt,
}

#[derive(Clone, PartialEq)]
struct Form {
    game: String,
    betting: String,
    small_blind: String,
    big_blind: String,
    seats: String,
    buy_in: String,
    auto: bool,
    remember: bool,
    /// "now" or "later".
    when: String,
    starts_at: String,
}

impl Form {
    fn from_terms(terms: &Terms) -> Form {
        Form {
            game: terms.game_type.clone(),
            betting: terms.betting_structure.clone(),
            small_blind: terms.small_blind.to_string(),
            big_blind: terms.big_blind.to_string(),
            seats: terms.max_players.to_string(),
            buy_in: terms.buy_in.to_string(),
            auto: terms.auto_consolidate,
            remember: false,
            when: "now".to_string(),
            starts_at: String::new(),
        }
    }
}

fn chips(text: &str) -> Option<u64> {
    let digits = text.trim().replace(',', "");
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn shown(amount: u64) -> String {
    format_chips(i64::try_from(amount).unwrap_or(i64::MAX))
}

/// Read the form. `Err((field, sentence))` names the input to fix.
fn form_terms(form: &Form) -> Result<Terms, (&'static str, String)> {
    let amount = |text: &str, field: &'static str, name: &str| {
        chips(text).ok_or_else(|| (field, format!("Enter the {} as a whole number of chips.", name)))
    };
    let terms = Terms {
        game_type: form.game.clone(),
        betting_structure: form.betting.clone(),
        small_blind: amount(&form.small_blind, "smallBlind", "small blind")?,
        big_blind: amount(&form.big_blind, "bigBlind", "big blind")?,
        max_players: form.seats.trim().parse::<u8>().map_err(|_| ("maxPlayers", "A table has 2 to 10 seats.".to_string()))?,
        buy_in: amount(&form.buy_in, "buyIn", "buy-in")?,
        auto_consolidate: form.auto,
    };
    match terms.problem() {
        Some(problem) => Err(problem),
        None => Ok(terms),
    }
}

/// Check a start time (Unix ms) against the server's clock: not in the
/// past, at most seven days ahead.
fn schedule_problem(at: f64, server_now: f64) -> Option<&'static str> {
    if !at.is_finite() {
        Some("Choose a date and time.")
    } else if at <= server_now {
        Some("The start time has already passed. Choose a later one, or start as soon as possible.")
    } else if at > server_now + matchmaking::SCHEDULE_MAX_MS {
        Some("A request can be scheduled at most seven days ahead.")
    } else {
        None
    }
}

pub enum Msg {
    Refresh,
    Loaded(Result<Status, MatchError>),
    Tick,
    OpenQuick,
    OpenQueue,
    OpenWaitlist(WaitlistTarget),
    CloseDialog,
    Edit(Field, String),
    ToggleAuto,
    ToggleRemember,
    SubmitQuick,
    QuickDone(Result<Receipt, MatchError>),
    /// Quick Seat found nothing: queue with the same settings.
    QueueSame,
    SubmitQueue,
    QueueDone(Result<Status, MatchError>),
    AskAccept,
    ConfirmAccept,
    AcceptDone(Result<Receipt, MatchError>),
    Cancel,
    CancelDone(Result<Status, MatchError>),
    Resend,
    Check,
    DismissNote,
    DismissEnded,
    /// The delayed read that stands for a burst of refresh events.
    ReadNow,
    CreateTable,
    OpenTable(String),
    StateChanged,
}

pub struct MatchPanel {
    status: Option<Status>,
    loading: bool,
    dialog: Option<Dialog>,
    form: Form,
    busy: Option<Busy>,
    /// `(field, sentence)` inside the open dialog.
    dialog_error: Option<(Option<String>, String)>,
    /// Quick Seat found no table: offer the queue.
    no_match: bool,
    /// `(is an error, sentence)` in the panel.
    note: Option<(bool, String)>,
    /// No reads before this time (a 429 said to wait).
    pause_until: f64,
    last_read: f64,
    /// Another read was asked for while one was in flight or too soon after
    /// the last: one read follows, however many events arrived.
    again: bool,
    _pending: Option<Timeout>,
    /// The ticket whose end was already followed by a read.
    lapsed: Option<String>,
    /// The seat deadline that already caused one re-read when it passed.
    seat_lapsed: Option<f64>,
    /// Re-reads made because the server could not check the seat.
    seat_tries: u8,
    /// When the last of those was sent.
    seat_tried_at: f64,
    /// The receipt whose seat was seen released (wallet and tables refreshed once).
    seat_released: Option<String>,
    /// A request that ended without the player ending it here: the ticket
    /// and whether its time ran out (otherwise it was cancelled or declined
    /// elsewhere). Shown until the next action.
    ended: Option<(Ticket, bool)>,
    /// The table whose name the lobby was asked to look up.
    asked_name: Option<String>,
    last_mark: Option<TicketMark>,
    first_input: NodeRef,
    close_button: NodeRef,
    submit_button: NodeRef,
    opener: Option<web_sys::HtmlElement>,
    focus_dialog: bool,
    _timer: Interval,
    _listeners: Vec<gloo_events::EventListener>,
}

fn now() -> f64 {
    js_sys::Date::now()
}

impl MatchPanel {
    fn read(&mut self, ctx: &Context<Self>) {
        if self.loading || now() < self.pause_until {
            return;
        }
        self.loading = true;
        self.last_read = now();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            link.send_message(Msg::Loaded(matchmaking::refresh().await));
        });
    }

    /// Read after a refresh event, at most once per `REFRESH_GAP_MS`: a
    /// burst of `matchmaking_changed` frames costs one read now and at most
    /// one more when it is over.
    fn coalesced_read(&mut self, ctx: &Context<Self>) {
        if self.loading {
            self.again = true;
            return;
        }
        let wait = REFRESH_GAP_MS - (now() - self.last_read);
        if wait <= 0.0 {
            self.read(ctx);
        } else if self._pending.is_none() {
            let link = ctx.link().clone();
            self._pending = Some(Timeout::new(wait as u32 + 1, move || link.send_message(Msg::ReadNow)));
        }
    }

    fn mark(&mut self, ctx: &Context<Self>) {
        let mark = self.status.as_ref().and_then(|status| status.live_ticket(now())).map(|ticket| TicketMark {
            table_id: ticket.table_id.clone(),
            offered: ticket.state == TicketState::Offered,
            position: ticket.position,
        });
        if mark != self.last_mark {
            self.last_mark = mark.clone();
            ctx.props().on_ticket.emit(mark);
        }
    }

    /// The sentence for a refusal: launch codes get the site-wide sentence
    /// and a status read; a 429 pauses the reads.
    fn refusal(&mut self, error: &MatchError) -> String {
        let launch = match error.kind {
            MatchErrorKind::Maintenance => Some("MAINTENANCE"),
            MatchErrorKind::FinancialFreeze => Some("FINANCIAL_FREEZE"),
            MatchErrorKind::FeatureDisabled => Some("FEATURE_DISABLED"),
            MatchErrorKind::PlayerCapacity => Some("PLAYER_CAPACITY"),
            _ => None,
        };
        if let MatchErrorKind::RateLimited(seconds) = error.kind {
            self.pause_until = now() + seconds.unwrap_or(60) as f64 * 1000.0;
        }
        launch.and_then(status_service::rejected).map(str::to_string).unwrap_or_else(|| error.message.clone())
    }

    fn open(&mut self, dialog: Dialog) {
        self.opener = super::controls::focused_element();
        self.dialog = Some(dialog);
        self.dialog_error = None;
        self.no_match = false;
        self.focus_dialog = true;
    }

    fn close(&mut self) {
        self.dialog = None;
        self.dialog_error = None;
        self.no_match = false;
        if let Some(opener) = self.opener.take() {
            if opener.is_connected() {
                let _ = opener.focus();
            }
        }
    }

    fn table_label(&self, ctx: &Context<Self>, table_id: &str) -> String {
        ctx.props().table_name.emit(table_id.to_string()).unwrap_or_else(|| "a table".to_string())
    }

    fn bankroll_problem(ctx: &Context<Self>, buy_in: u64) -> Option<String> {
        let bankroll = ctx.props().bankroll;
        (bankroll < i64::MAX && i64::try_from(buy_in).map_or(true, |amount| amount > bankroll))
            .then(|| format!("Your bankroll is {} chips.", format_chips(bankroll)))
    }

    fn kept_status(&mut self) {
        if let Some(status) = matchmaking::status() {
            self.status = Some(status);
        }
    }

    fn handle(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::Refresh => {
                self.coalesced_read(ctx);
                false
            }
            Msg::ReadNow => {
                self._pending = None;
                self.again = false;
                self.read(ctx);
                false
            }
            Msg::CreateTable => {
                self.close();
                ctx.props().on_create_table.emit(());
                true
            }
            Msg::StateChanged => {
                self.kept_status();
                self.mark(ctx);
                true
            }
            Msg::Loaded(result) => {
                self.loading = false;
                if self.again {
                    self.again = false;
                    self.coalesced_read(ctx);
                }
                let checking = self.busy == Some(Busy::Check);
                if checking {
                    self.busy = None;
                }
                match result {
                    Ok(status) => {
                        if self.dialog.is_none() {
                            self.form = Form::from_terms(&status.preferences);
                        }
                        let live = live_seat(&status);
                        match live.as_ref().map(|read| read.seat.state) {
                            Some(SeatState::Unknown) => {}
                            Some(SeatState::Absent) => {
                                self.seat_tries = 0;
                                // The seat was released: show the wallet and the tables as they are
                                // before anything offers a new buy-in. Once per receipt.
                                let receipt = status.last_match.as_ref().map(|last| last.id.clone());
                                if receipt.is_some() && self.seat_released != receipt {
                                    self.seat_released = receipt;
                                    api::notify(api::WALLET_EVENT);
                                    ctx.props().on_changed.emit(());
                                }
                            }
                            // A run-out deadline keeps its own count of re-reads.
                            Some(_) if live.as_ref().is_some_and(|read| read.seconds_left(now()) == Some(0)) => {}
                            _ => self.seat_tries = 0,
                        }
                        self.status = Some(status);
                        if checking {
                            ctx.props().on_changed.emit(());
                        }
                    }
                    Err(error) => {
                        let text = self.refusal(&error);
                        // A background read that fails says nothing new.
                        if checking || matches!(error.kind, MatchErrorKind::RateLimited(_)) {
                            self.note = Some((true, text));
                        }
                    }
                }
                self.mark(ctx);
                true
            }
            Msg::Tick => {
                let Some(status) = self.status.clone() else { return false };
                let time = now();
                let seat_shown = self.seat_tick(ctx, &status, time);
                let Some(ticket) = status.ticket.clone() else { return seat_shown };
                if status.live_ticket(time).is_none() {
                    // It ran out: read once what the server did with it.
                    if self.lapsed.as_deref() != Some(ticket.ticket_id.as_str()) {
                        self.lapsed = Some(ticket.ticket_id.clone());
                        self.read(ctx);
                        ctx.props().on_changed.emit(());
                    }
                    self.mark(ctx);
                    return true;
                }
                let hidden = web_sys::window().and_then(|window| window.document()).is_some_and(|document| document.hidden());
                if !hidden && time - self.last_read >= TICKET_REFRESH_SECONDS * 1000.0 {
                    self.read(ctx);
                }
                // The countdown texts move.
                true
            }
            Msg::OpenQuick | Msg::OpenQueue => {
                if let Some(status) = &self.status {
                    self.form = Form::from_terms(&status.preferences);
                }
                self.note = None;
                self.open(if matches!(msg, Msg::OpenQuick) { Dialog::Quick } else { Dialog::Queue });
                true
            }
            Msg::OpenWaitlist(target) => {
                if self.busy.is_some() {
                    return false;
                }
                let preferred = self.status.as_ref().map(|status| status.preferences.clone()).unwrap_or_default();
                self.form = Form::from_terms(&preferred);
                let wanted = i64::try_from(preferred.buy_in)
                    .unwrap_or(i64::MAX)
                    .clamp(target.min_buy_in, target.max_buy_in.max(target.min_buy_in));
                self.form.buy_in = wanted.to_string();
                self.note = None;
                self.open(Dialog::Waitlist(target));
                true
            }
            Msg::CloseDialog => {
                if self.busy.is_some() {
                    return false;
                }
                self.close();
                true
            }
            Msg::Edit(field, value) => {
                match field {
                    Field::Game => self.form.game = value,
                    Field::Betting => self.form.betting = value,
                    Field::SmallBlind => self.form.small_blind = value,
                    Field::BigBlind => self.form.big_blind = value,
                    Field::Seats => self.form.seats = value,
                    Field::BuyIn => self.form.buy_in = value,
                    Field::When => self.form.when = value,
                    Field::StartsAt => self.form.starts_at = value,
                }
                self.dialog_error = None;
                self.no_match = false;
                true
            }
            Msg::ToggleAuto => {
                self.form.auto = !self.form.auto;
                self.no_match = false;
                true
            }
            Msg::ToggleRemember => {
                self.form.remember = !self.form.remember;
                true
            }
            Msg::SubmitQuick => {
                if self.busy.is_some() {
                    return false;
                }
                self.no_match = false;
                if let Some(reason) = status_service::funding_blocked() {
                    self.dialog_error = Some((None, reason.to_string()));
                    return true;
                }
                let terms = match form_terms(&self.form) {
                    Ok(terms) => terms,
                    Err((field, text)) => {
                        self.dialog_error = Some((Some(field.to_string()), text));
                        return true;
                    }
                };
                if let Some(text) = Self::bankroll_problem(ctx, terms.buy_in) {
                    self.dialog_error = Some((Some("buyIn".to_string()), text));
                    return true;
                }
                if matchmaking::join_in_the_way(None).is_some() {
                    self.close();
                    self.note = Some((true, matchmaking::JOIN_UNRESOLVED_TEXT.to_string()));
                    return true;
                }
                let attempt = match matchmaking::begin_quick_seat(&terms) {
                    Ok(attempt) => attempt,
                    Err(_) => {
                        // The panel behind the dialog says what is unresolved.
                        self.close();
                        self.note = Some((true, "An earlier seat request has no confirmed result yet. Resolve it first; nothing new was sent.".to_string()));
                        return true;
                    }
                };
                self.busy = Some(Busy::Quick);
                self.dialog_error = None;
                let remember = self.form.remember;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    if remember {
                        // Settings only; a failure here neither stops nor repeats the seat request.
                        let _ = matchmaking::save_preferences(&terms).await;
                    }
                    link.send_message(Msg::QuickDone(matchmaking::quick_seat(&attempt).await));
                });
                true
            }
            Msg::Resend => {
                if self.busy.is_some() {
                    return false;
                }
                let Some(attempt) = matchmaking::unresolved_attempt() else { return false };
                if let Some(reason) = status_service::funding_blocked() {
                    self.note = Some((true, reason.to_string()));
                    return true;
                }
                // Also a re-send waits for an ordinary join or leave that
                // is in doubt; the kept request stays as it is.
                if matchmaking::join_in_the_way(None).is_some() {
                    self.note = Some((true, matchmaking::JOIN_UNRESOLVED_TEXT.to_string()));
                    return true;
                }
                self.busy = Some(Busy::Resend);
                self.note = None;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    link.send_message(Msg::QuickDone(matchmaking::quick_seat(&attempt).await));
                });
                true
            }
            Msg::QuickDone(result) => {
                let resent = self.busy == Some(Busy::Resend);
                self.busy = None;
                self.kept_status();
                ctx.props().on_changed.emit(());
                match result {
                    Ok(receipt) => {
                        self.close();
                        ctx.props().on_open_table.emit(receipt.table_id);
                    }
                    Err(error) if error.kind == MatchErrorKind::NoMatch && self.dialog == Some(Dialog::Quick) => {
                        self.no_match = true;
                        self.dialog_error = None;
                    }
                    Err(error) if error.uncertain() => {
                        // The panel now shows the unresolved request.
                        self.close();
                        self.note = resent.then(|| {
                            (true, "Still no confirmed result: the request could not be delivered, or was not answered. Nothing new was started. Wait half a minute, then check again or send the same request again.".to_string())
                        });
                    }
                    Err(error) => {
                        let field = match &error.kind {
                            MatchErrorKind::InvalidInput(field) => field.clone(),
                            _ => None,
                        };
                        let text = self.refusal(&error);
                        if self.dialog.is_some() {
                            self.dialog_error = Some((field, text));
                        } else {
                            self.note = Some((true, text));
                        }
                    }
                }
                self.mark(ctx);
                true
            }
            Msg::QueueSame | Msg::SubmitQueue => {
                if self.busy.is_some() {
                    return false;
                }
                let same = matches!(msg, Msg::QueueSame);
                let target = match &self.dialog {
                    Some(Dialog::Waitlist(target)) => Some(target.clone()),
                    _ => None,
                };
                let terms = match &target {
                    // The table supplies rules and blinds; only the buy-in is the player's.
                    Some(target) => {
                        let Some(buy_in) = chips(&self.form.buy_in) else {
                            self.dialog_error = Some((Some("buyIn".to_string()), "Enter the buy-in as a whole number of chips.".to_string()));
                            return true;
                        };
                        if i64::try_from(buy_in).map_or(true, |amount| amount < target.min_buy_in || amount > target.max_buy_in) {
                            self.dialog_error = Some((
                                Some("buyIn".to_string()),
                                format!("This table takes a buy-in between {} and {} chips.", format_chips(target.min_buy_in), format_chips(target.max_buy_in)),
                            ));
                            return true;
                        }
                        Terms { buy_in, auto_consolidate: self.form.auto, ..Terms::default() }
                    }
                    None => match form_terms(&self.form) {
                        Ok(terms) => terms,
                        Err((field, text)) => {
                            self.dialog_error = Some((Some(field.to_string()), text));
                            return true;
                        }
                    },
                };
                let starts_at = if same || target.is_some() || self.form.when != "later" {
                    None
                } else {
                    let server_now = self.status.as_ref().map(|status| status.server_now(now())).unwrap_or_else(now);
                    let at = if self.form.starts_at.trim().is_empty() {
                        f64::NAN
                    } else {
                        js_sys::Date::new(&JsValue::from_str(self.form.starts_at.trim())).get_time()
                    };
                    if let Some(problem) = schedule_problem(at, server_now) {
                        self.dialog_error = Some((Some("startsAt".to_string()), problem.to_string()));
                        return true;
                    }
                    Some(at)
                };
                self.busy = Some(Busy::Queue);
                self.dialog_error = None;
                let remember = self.form.remember && target.is_none();
                let table_id = target.map(|target| target.id);
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    if remember {
                        let _ = matchmaking::save_preferences(&terms).await;
                    }
                    link.send_message(Msg::QueueDone(matchmaking::queue(table_id.as_deref(), starts_at, &terms).await));
                });
                true
            }
            Msg::QueueDone(result) => {
                self.busy = None;
                match result {
                    Ok(status) => {
                        let offered = status.ticket.as_ref().is_some_and(|ticket| ticket.state == TicketState::Offered);
                        self.status = Some(status);
                        self.close();
                        self.note = Some((
                            false,
                            if offered {
                                "A seat is free now and is being held for you. Accept it below to sit down; no chips have been taken yet.".to_string()
                            } else {
                                "Your request is in. No chips are taken until you accept a seat.".to_string()
                            },
                        ));
                        ctx.props().on_changed.emit(());
                    }
                    Err(error) => {
                        self.kept_status();
                        let field = match &error.kind {
                            MatchErrorKind::InvalidInput(field) => field.clone(),
                            _ => None,
                        };
                        let text = match error.kind {
                            MatchErrorKind::NoMatch => "This table is not open for a waitlist any more. Refresh the list and pick another.".to_string(),
                            MatchErrorKind::Conflict if self.status.as_ref().is_some_and(|status| status.ticket.is_some()) => {
                                "You already have a request open. Cancel it before making another.".to_string()
                            }
                            MatchErrorKind::Conflict => {
                                "The request does not fit this table: check the buy-in against the table's limits, and that you are not already seated there.".to_string()
                            }
                            _ => self.refusal(&error),
                        };
                        self.dialog_error = Some((field, text));
                    }
                }
                self.mark(ctx);
                true
            }
            Msg::AskAccept => {
                let Some(ticket) = self.status.as_ref().and_then(|status| status.live_ticket(now())).cloned() else { return false };
                if ticket.state != TicketState::Offered {
                    return false;
                }
                self.note = None;
                self.open(Dialog::Accept(ticket));
                true
            }
            Msg::ConfirmAccept => {
                if self.busy.is_some() {
                    return false;
                }
                let Some(Dialog::Accept(ticket)) = self.dialog.clone() else { return false };
                if let Some(reason) = status_service::funding_blocked() {
                    self.dialog_error = Some((None, reason.to_string()));
                    return true;
                }
                // The held seat may have run out while the dialog was open.
                let still = self.status.as_ref().and_then(|status| status.live_ticket(now())).map(|live| live.ticket_id.clone());
                if still.as_deref() != Some(ticket.ticket_id.as_str()) {
                    self.dialog_error = Some((None, "The offer has run out. Nothing was taken from your wallet.".to_string()));
                    return true;
                }
                if let Some(text) = Self::bankroll_problem(ctx, ticket.preferences.buy_in) {
                    self.dialog_error = Some((None, text));
                    return true;
                }
                if matchmaking::join_in_the_way(ticket.table_id.as_deref()).is_some() {
                    self.dialog_error = Some((None, matchmaking::JOIN_UNRESOLVED_TEXT.to_string()));
                    return true;
                }
                self.busy = Some(Busy::Accept);
                self.dialog_error = None;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    link.send_message(Msg::AcceptDone(matchmaking::accept(&ticket).await));
                });
                true
            }
            Msg::AcceptDone(result) => {
                self.busy = None;
                self.kept_status();
                ctx.props().on_changed.emit(());
                match result {
                    Ok(receipt) => {
                        self.close();
                        ctx.props().on_open_table.emit(receipt.table_id);
                    }
                    Err(error) if error.uncertain() => {
                        self.close();
                        self.note = None;
                    }
                    Err(error) => {
                        let text = match error.kind {
                            MatchErrorKind::Conflict => "The offer is no longer open: it ran out or was withdrawn. Nothing was taken from your wallet.".to_string(),
                            _ => self.refusal(&error),
                        };
                        self.close();
                        self.note = Some((true, text));
                    }
                }
                self.mark(ctx);
                true
            }
            Msg::Cancel => {
                if self.busy.is_some() {
                    return false;
                }
                let Some(ticket) = self.status.as_ref().and_then(|status| status.ticket.clone()) else { return false };
                self.busy = Some(Busy::Cancel);
                self.note = None;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    link.send_message(Msg::CancelDone(matchmaking::cancel(&ticket.ticket_id).await));
                });
                true
            }
            Msg::CancelDone(result) => {
                self.busy = None;
                match result {
                    Ok(status) => {
                        self.status = Some(status);
                        self.note = Some((false, "Your request was cancelled. No chips were taken.".to_string()));
                    }
                    Err(error) => {
                        self.kept_status();
                        let text = match error.kind {
                            MatchErrorKind::Conflict => "That request was already gone: it ran out, or the seat was taken. Your status has been read again.".to_string(),
                            _ => self.refusal(&error),
                        };
                        self.note = Some((true, text));
                    }
                }
                ctx.props().on_changed.emit(());
                self.mark(ctx);
                true
            }
            Msg::Check => {
                if self.busy.is_some() {
                    return false;
                }
                self.note = None;
                if now() < self.pause_until {
                    self.note = Some((true, "Too many matchmaking requests just now. Wait a little and check again.".to_string()));
                    return true;
                }
                if !self.loading {
                    self.read(ctx);
                }
                self.busy = Some(Busy::Check);
                // Chips may have moved either way.
                api::notify(api::WALLET_EVENT);
                true
            }
            Msg::DismissNote => {
                self.note = None;
                true
            }
            Msg::DismissEnded => true,
            Msg::OpenTable(table_id) => {
                ctx.props().on_open_table.emit(table_id);
                false
            }
        }
    }
}

impl Component for MatchPanel {
    type Message = Msg;
    type Properties = MatchPanelProps;

    // (`update` wraps `handle` to notice a request ending by itself.)

    fn create(ctx: &Context<Self>) -> Self {
        let link = ctx.link().clone();
        let timer = {
            let link = link.clone();
            Interval::new(1_000, move || link.send_message(Msg::Tick))
        };
        let mut listeners = Vec::new();
        if let Some(window) = web_sys::window() {
            // The socket said the ticket changed (any kind, "refresh"
            // included), or the service came back: read again.
            for event in [matchmaking::CHANGED_EVENT, api::NETWORK_EVENT, super::lobby_data::NOTIFY_RECONNECT_EVENT] {
                let link = link.clone();
                listeners.push(gloo_events::EventListener::new(&window, event, move |_| link.send_message(Msg::Refresh)));
            }
            for event in [matchmaking::STATE_EVENT, status_service::STATUS_EVENT] {
                let link = link.clone();
                listeners.push(gloo_events::EventListener::new(&window, event, move |_| link.send_message(Msg::StateChanged)));
            }
            if let Some(document) = window.document() {
                let link = link.clone();
                let watched = document.clone();
                listeners.push(gloo_events::EventListener::new(&document, "visibilitychange", move |_| {
                    if !watched.hidden() {
                        link.send_message(Msg::Refresh);
                    }
                }));
            }
        }
        link.send_message(Msg::Refresh);
        let status = matchmaking::status();
        Self {
            form: Form::from_terms(&status.as_ref().map(|status| status.preferences.clone()).unwrap_or_default()),
            status,
            loading: false,
            dialog: None,
            busy: None,
            dialog_error: None,
            no_match: false,
            note: None,
            pause_until: 0.0,
            last_read: 0.0,
            again: false,
            _pending: None,
            lapsed: None,
            seat_lapsed: None,
            seat_tries: 0,
            seat_tried_at: 0.0,
            seat_released: None,
            ended: None,
            asked_name: None,
            last_mark: None,
            first_input: NodeRef::default(),
            close_button: NodeRef::default(),
            submit_button: NodeRef::default(),
            opener: None,
            focus_dialog: false,
            _timer: timer,
            _listeners: listeners,
        }
    }

    fn changed(&mut self, ctx: &Context<Self>, old: &Self::Properties) -> bool {
        let props = ctx.props();
        if props.waitlist_seq != old.waitlist_seq {
            if let Some(target) = props.waitlist.clone() {
                ctx.link().send_message(Msg::OpenWaitlist(target));
            }
        }
        true
    }

    fn rendered(&mut self, _ctx: &Context<Self>, _first_render: bool) {
        if self.focus_dialog {
            self.focus_dialog = false;
            focus_node(&self.first_input);
        }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        let before = self.status.as_ref().and_then(|status| status.ticket.clone());
        // Ended by the player here: said by the action's own note.
        // (The service announces the new state before the action's answer
        // arrives here, so an action in flight counts as well.)
        let own = matches!(msg, Msg::AcceptDone(_) | Msg::CancelDone(_)) || matches!(self.busy, Some(Busy::Accept | Busy::Cancel));
        let starts_over = matches!(msg, Msg::OpenQuick | Msg::OpenQueue | Msg::OpenWaitlist(_) | Msg::DismissEnded);
        let render = self.handle(ctx, msg);
        if starts_over {
            self.ended = None;
        }
        if let (Some(before), Some(status)) = (before, self.status.as_ref()) {
            match matchmaking::ticket_end(&before, status) {
                matchmaking::TicketEnd::Open => {}
                end @ (matchmaking::TicketEnd::RanOut | matchmaking::TicketEnd::Closed) if !own => {
                    self.ended = Some((before, end == matchmaking::TicketEnd::RanOut));
                }
                _ => self.ended = None,
            }
        }
        if self.status.as_ref().is_some_and(|status| status.ticket.is_some()) {
            self.ended = None;
        }
        // A table the lobby has not listed yet (a new one opened for two
        // waiting players): have the lobby read its lists once, for the name.
        let unnamed = self
            .status
            .as_ref()
            .and_then(|status| status.ticket.as_ref())
            .and_then(|ticket| ticket.table_id.clone())
            .filter(|table_id| ctx.props().table_name.emit(table_id.clone()).is_none());
        if let Some(table_id) = unnamed {
            if self.asked_name.as_deref() != Some(table_id.as_str()) {
                self.asked_name = Some(table_id);
                ctx.props().on_changed.emit(());
            }
        }
        render
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        if !matchmaking::supported() {
            return html! {};
        }
        let link = ctx.link();
        let time = now();
        let status = self.status.as_ref();
        let ticket = status.and_then(|status| status.ticket.as_ref());
        let live = status.and_then(|status| status.live_ticket(time));
        let blocked = matchmaking::funding_block(matchmaking::unresolved_attempt().as_ref(), status);
        let funding_off = status_service::funding_blocked();
        let busy = self.busy.is_some();
        let has_request = live.is_some() || blocked.is_some();

        html! {
            <section class="match-panel" aria-label="Quick Seat and waitlists">
                <div class="match-panel-head">
                    <h3>{"Quick Seat"}</h3>
                    <p class="match-panel-sub">
                        {"Sit at a public cash table that matches your settings, or queue for one. Chips leave your wallet only when you confirm a seat."}
                    </p>
                </div>

                if let Some((is_error, text)) = &self.note {
                    <div class={classes!("lobby-notice", "match-note", if *is_error { "error" } else { "success" })}
                        role={ if *is_error { "alert" } else { "status" } }>
                        <span class="lobby-notice-text">{text}</span>
                        <button type="button" class="lobby-notice-close" aria-label="Dismiss"
                            onclick={link.callback(|_: MouseEvent| Msg::DismissNote)}>{"×"}</button>
                    </div>
                }

                { self.view_unresolved(ctx, blocked.as_ref()) }
                { self.view_last(ctx, status, blocked.is_some(), time) }

                if let (Some(status), Some(ticket)) = (status, ticket) {
                    { self.view_ticket(ctx, status, ticket, live.is_some(), time) }
                } else if let Some((ticket, ran_out)) = &self.ended {
                    <div class="match-ticket expired" role="status" data-state={ if *ran_out { "expired" } else { "closed" } }>
                        <h4>{ if *ran_out { "Your request has run out" } else { "Your request is no longer open" } }</h4>
                        <p>{ match (*ran_out, ticket.state == TicketState::Offered) {
                            (true, true) => "The seat was held for you but the time ran out. No chips were taken.",
                            (true, false) => "No seat came up in time. No chips were taken.",
                            (false, true) => "The seat that was held for you was declined, here or on another device. No chips were taken.",
                            (false, false) => "It was cancelled, here or on another device. No chips were taken.",
                        } }</p>
                        <div class="match-ticket-actions">
                            <button type="button" class="lobby-btn ghost small match-ended-ok" onclick={link.callback(|_: MouseEvent| Msg::DismissEnded)}>{"OK"}</button>
                        </div>
                    </div>
                }

                if let Some(reason) = funding_off {
                    <p class="match-blocked" role="status">{reason}</p>
                }

                <div class="match-actions">
                    <button type="button" class="lobby-btn primary quick-seat-btn"
                        disabled={busy || has_request || funding_off.is_some()}
                        title={ if has_request { "Finish or cancel your open request first" } else { "Choose the settings and the buy-in, then confirm" } }
                        onclick={link.callback(|_: MouseEvent| Msg::OpenQuick)}>
                        {"Quick Seat"}
                    </button>
                    <button type="button" class="lobby-btn secondary match-queue-btn"
                        disabled={busy || has_request}
                        title={ if has_request { "You can have one request at a time" } else { "Wait for a matching table now, or at a time you choose" } }
                        onclick={link.callback(|_: MouseEvent| Msg::OpenQueue)}>
                        {"Queue for a game"}
                    </button>
                    if status.is_none() && self.loading {
                        <span class="match-loading" role="status">{"Reading your matchmaking status…"}</span>
                    }
                </div>

                { self.view_dialog(ctx) }
            </section>
        }
    }
}

impl MatchPanel {
    fn view_unresolved(&self, ctx: &Context<Self>, blocked: Option<&Blocked>) -> Html {
        let Some(blocked) = blocked else { return html! {} };
        let link = ctx.link();
        let (amount, table, own, number) = match blocked {
            Blocked::UnresolvedAttempt(attempt) => (Some(attempt.buy_in), None, true, attempt.key.clone()),
            Blocked::UnresolvedMatch(last) => (last.buy_in, Some(last.table_id.clone()), false, last.id.clone()),
        };
        let checking = self.busy == Some(Busy::Check);
        let resending = self.busy == Some(Busy::Resend);
        html! {
            <div class="match-unresolved" role="alert">
                <h4>{"A seat request has no confirmed result"}</h4>
                <p>
                    { match amount {
                        Some(amount) => format!("The server has not confirmed whether the seat for {} chips is yours. ", shown(amount)),
                        None => "The server has not confirmed whether the seat is yours. ".to_string(),
                    } }
                    {"Do not buy in anywhere else for it. Check your tables and wallet: if you are seated, the table is in your list; if not, the chips are in your wallet."}
                </p>
                <div class="match-unresolved-actions">
                    <button type="button" class="lobby-btn primary match-check-btn" disabled={self.busy.is_some()}
                        onclick={link.callback(|_: MouseEvent| Msg::Check)}>
                        { if checking { "Checking…" } else { "Check again" } }
                    </button>
                    if let Some(table_id) = table {
                        <button type="button" class="lobby-btn secondary match-open-btn" disabled={self.busy.is_some()}
                            onclick={link.callback(move |_: MouseEvent| Msg::OpenTable(table_id.clone()))}>
                            {"Look at the table"}
                        </button>
                    }
                    if own {
                        <button type="button" class="lobby-btn ghost match-resend-btn" disabled={self.busy.is_some()}
                            title="Sends exactly the same request with the same key: it cannot buy in twice"
                            onclick={link.callback(|_: MouseEvent| Msg::Resend)}>
                            { if resending { "Sending…" } else { "Send the same request again" } }
                        </button>
                    }
                </div>
                <p class="lobby-hint">
                    {"If the wallet and tables still disagree later, contact support and quote the request number "}
                    <code class="match-receipt">{number}</code>
                    {"."}
                </p>
            </div>
        }
    }

    /// Once a second: keep the seat's deadline current. When it passes, read
    /// once what the table did; while the server cannot check the seat, read
    /// again a few times, spaced out. Returns whether a countdown is showing.
    fn seat_tick(&mut self, ctx: &Context<Self>, status: &Status, time: f64) -> bool {
        let Some(read) = live_seat(status) else { return false };
        let hidden = web_sys::window().and_then(|window| window.document()).is_some_and(|document| document.hidden());
        match read.seat.state {
            SeatState::Unknown => {
                if !hidden && !self.loading && self.seat_tries < SEAT_RETRIES && time - self.seat_tried_at >= SEAT_RETRY_MS {
                    self.seat_tries += 1;
                    self.seat_tried_at = time;
                    self.read(ctx);
                }
                false
            }
            state if state.funded() => {
                let Some(left) = read.seconds_left(time) else { return false };
                if left == 0 {
                    // The table releases the seat a moment after the deadline:
                    // read a few times, spaced out, until it says what it did.
                    if self.seat_lapsed != read.seat.expires_at {
                        self.seat_lapsed = read.seat.expires_at;
                        self.seat_tries = 0;
                        self.seat_tried_at = 0.0;
                    }
                    if !hidden && !self.loading && self.seat_tries < SEAT_RETRIES && time - self.seat_tried_at >= SEAT_RETRY_MS {
                        self.seat_tries += 1;
                        self.seat_tried_at = time;
                        self.read(ctx);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// A recent attempt that ended: a seat, a move to another table, or a refusal.
    fn view_last(&self, ctx: &Context<Self>, status: Option<&Status>, unresolved: bool, time: f64) -> Html {
        let Some(status) = status else { return html! {} };
        let Some(last) = status.last_match.as_ref() else { return html! {} };
        if unresolved || status.server_now(time) - last.created_at > RECENT_MS {
            return html! {};
        }
        let link = ctx.link();
        let table_id = last.table_id.clone();
        let table = self.table_label(ctx, &last.table_id);
        match (&last.state, last.source_table_id.is_some()) {
            (MatchState::Seated, moved) => {
                // The receipt says how the request ended; only the live seat
                // says whether there is still a seat to return to.
                let Some(read) = live_seat(status) else { return html! {} };
                let open = html! {
                    <button type="button" class="lobby-btn secondary small match-open-btn"
                        onclick={link.callback(move |_: MouseEvent| Msg::OpenTable(table_id.clone()))}>
                        {"Open table"}
                    </button>
                };
                let left = read.seconds_left(time);
                match read.seat.state {
                    SeatState::Absent => html! {
                        <div class="match-last released" role="status" data-seat="absent">
                            { format!("You no longer have a seat at {}. Its chips are back in your wallet; nothing is reserved there now.", table) }
                        </div>
                    },
                    SeatState::Unknown => html! {
                        <div class="match-last unchecked" role="status" data-seat="unknown">
                            <span>
                                { format!("The server could not check your seat at {} just now. ", table) }
                                { if self.seat_tries < SEAT_RETRIES { "Checking again…" } else { "Open the table to see it; do not buy in again before you have." } }
                            </span>
                            {open}
                        </div>
                    },
                    state => html! {
                        <div class="match-last seated" role="status" data-seat={seat_word(state)}>
                            <span>
                                { if moved {
                                    format!("You were moved to {} so that you have opponents. Your chips moved with you.", table)
                                } else {
                                    format!("You were seated at {}{}. That seat is already paid for.", table,
                                        last.buy_in.map(|amount| format!(" with {} chips", shown(amount))).unwrap_or_default())
                                } }
                                { match (state, left) {
                                    (_, Some(0)) => html! { <span class="match-seat-deadline">{" Its time has run out; checking what the table did…"}</span> },
                                    (SeatState::AwaitingArrival, Some(left)) => html! { <span class="match-seat-deadline">
                                        {" Open the table within "}<strong class="match-clock">{clock(left)}</strong>
                                        {" to take the seat; otherwise it is given up and the chips return to your wallet."}</span> },
                                    (SeatState::Disconnected, Some(left)) => html! { <span class="match-seat-deadline">
                                        {" You are not connected to it. Open the table within "}<strong class="match-clock">{clock(left)}</strong>
                                        {" to keep the seat."}</span> },
                                    (_, Some(left)) => html! { <span class="match-seat-deadline">
                                        {" You are not connected to it yet: open the table within "}<strong class="match-clock">{clock(left)}</strong>
                                        {", or the seat is given up and its chips return to your wallet."}</span> },
                                    (SeatState::AwaitingArrival, None) => html! { {" Open the table to take the seat."} },
                                    (SeatState::Disconnected, None) => html! { {" You are not connected to it: open the table to keep the seat."} },
                                    _ => html! {},
                                } }
                            </span>
                            {open}
                        </div>
                    },
                }
            }
            (MatchState::Failed, _) => html! {
                <div class="match-last failed" role="status">
                    { match last.message.as_deref() {
                        Some(message) => format!("Your last seat request was refused: {}. Nothing was taken from your wallet.", message.trim_end_matches('.')),
                        None => "Your last seat request was refused. Nothing was taken from your wallet.".to_string(),
                    } }
                </div>
            },
            (MatchState::Cancelled, true) => html! {
                <div class="match-last" role="status">
                    {"A move to a busier table was cancelled. You keep your seat."}
                </div>
            },
            _ => html! {},
        }
    }

    fn view_ticket(&self, ctx: &Context<Self>, status: &Status, ticket: &Ticket, live: bool, time: f64) -> Html {
        let link = ctx.link();
        let buy_in = shown(ticket.preferences.buy_in);
        let place = match &ticket.table_id {
            Some(table_id) => self.table_label(ctx, table_id),
            None => "any matching table".to_string(),
        };
        let cancelling = self.busy == Some(Busy::Cancel);
        let cancel = html! {
            <button type="button" class="lobby-btn ghost match-cancel-btn" disabled={self.busy.is_some()}
                onclick={link.callback(|_: MouseEvent| Msg::Cancel)}>
                { if cancelling { "Cancelling…" } else if ticket.state == TicketState::Offered { "Decline the seat" } else { "Cancel request" } }
            </button>
        };
        if !live {
            return html! {
                <div class="match-ticket expired" role="status" data-state="expired">
                    <h4>{"Your request has run out"}</h4>
                    <p>{ if ticket.state == TicketState::Offered {
                        "The seat was held for you but the time ran out. No chips were taken."
                    } else {
                        "No seat came up in time. No chips were taken."
                    } }</p>
                </div>
            };
        }
        let left = status.seconds_until(ticket.expires_at, time);
        match &ticket.state {
            TicketState::Offered => html! {
                <div class="match-ticket offered" role="status" data-state="offered">
                    <h4>{format!("A seat is held for you at {}", place)}</h4>
                    <p class="match-rules">{format!("{} · buy-in {} chips", describe(&ticket.preferences), buy_in)}</p>
                    <p class="match-countdown">
                        {"Held for "}
                        <strong class="match-clock" aria-hidden="true">{clock(left)}</strong>
                        <span class="sr-only">{"about a minute at most"}</span>
                        {". Accepting takes the buy-in from your wallet; declining or letting it run out takes nothing."}
                    </p>
                    <div class="match-ticket-actions">
                        <button type="button" class="lobby-btn primary match-accept-btn"
                            disabled={self.busy.is_some() || status_service::funding_blocked().is_some()}
                            onclick={link.callback(|_: MouseEvent| Msg::AskAccept)}>
                            {format!("Accept for {} chips…", buy_in)}
                        </button>
                        {cancel}
                    </div>
                </div>
            },
            TicketState::Scheduled => html! {
                <div class="match-ticket scheduled" role="status" data-state="scheduled">
                    <h4>{format!("Scheduled for {}", local_time(ticket.starts_at))}</h4>
                    <p class="match-rules">{format!("{} · buy-in {} chips · {}", describe(&ticket.preferences), buy_in, place)}</p>
                    <p>
                        {format!("Matching opens then and runs until {}. This guarantees neither an opponent nor a start time. No chips are taken until you accept a seat.",
                            local_time(ticket.expires_at))}
                    </p>
                    <div class="match-ticket-actions">{cancel}</div>
                </div>
            },
            state => html! {
                <div class="match-ticket waiting" role="status" data-state="waiting">
                    <h4>
                        { match (&ticket.table_id, ticket.position) {
                            (Some(_), Some(position)) => format!("On the waitlist for {}: position {}", place, position),
                            (Some(_), None) => format!("On the waitlist for {}", place),
                            (None, Some(position)) => format!("Waiting for a table: position {}", position),
                            (None, None) => "Waiting for a table".to_string(),
                        } }
                    </h4>
                    <p class="match-rules">{format!("{} · buy-in {} chips", describe(&ticket.preferences), buy_in)}</p>
                    <p>
                        { if matches!(state, TicketState::Other(_)) { "The server reports a state this page does not know. " } else { "" } }
                        {format!("When a seat comes up it is held for you for up to a minute and you decide whether to take it. The request ends at {}", local_time(ticket.expires_at))}
                        {" (in "}<span class="match-clock" aria-hidden="true">{clock(left)}</span>{"). No chips are taken while you wait."}
                    </p>
                    <div class="match-ticket-actions">{cancel}</div>
                </div>
            },
        }
    }

    fn field_error(&self, field: &str) -> Option<String> {
        self.dialog_error.as_ref().filter(|(named, _)| named.as_deref() == Some(field)).map(|(_, text)| text.clone())
    }

    fn view_number(&self, ctx: &Context<Self>, id: &'static str, label: &'static str, field: Field, key: &'static str, value: &str, first: bool, disabled: bool) -> Html {
        let error = self.field_error(key);
        let oninput = ctx.link().callback(move |event: InputEvent| Msg::Edit(field, input_value(&event)));
        html! {
            <div class={classes!("lobby-field", error.is_some().then_some("invalid"))}>
                <label for={id}>{label}</label>
                <input ref={ if first { self.first_input.clone() } else { NodeRef::default() } }
                    id={id} class="lobby-input" type="text" inputmode="numeric" autocomplete="off"
                    value={value.to_string()} disabled={disabled}
                    aria-invalid={error.is_some().to_string()}
                    aria-describedby={error.is_some().then(|| format!("{}-error", id))}
                    {oninput} />
                if let Some(error) = error {
                    <p class="lobby-field-error" id={format!("{}-error", id)} role="alert">{error}</p>
                }
            </div>
        }
    }

    fn view_terms_form(&self, ctx: &Context<Self>, disabled: bool) -> Html {
        let link = ctx.link();
        let pick = |field: Field| link.callback(move |value: String| Msg::Edit(field, value));
        let seats: Vec<(AttrValue, AttrValue)> =
            (2..=10u8).map(|n| (AttrValue::from(n.to_string()), AttrValue::from(format!("{} seats", n)))).collect();
        html! {
            <>
                { self.view_number(ctx, "match-buy-in", "Buy-in (chips)", Field::BuyIn, "buyIn", &self.form.buy_in, true, disabled) }
                <div class="match-form-row">
                    <div class="lobby-field">
                        <label for="match-game">{"Game"}</label>
                        <LobbySelect id="match-game" value={AttrValue::from(self.form.game.clone())} disabled={disabled}
                            options={vec![(AttrValue::from("texas_holdem"), AttrValue::from("Texas Hold'em")), (AttrValue::from("omaha"), AttrValue::from("Omaha"))]}
                            onchange={pick(Field::Game)} />
                    </div>
                    <div class="lobby-field">
                        <label for="match-betting">{"Betting"}</label>
                        <LobbySelect id="match-betting" value={AttrValue::from(self.form.betting.clone())} disabled={disabled}
                            options={vec![(AttrValue::from("no_limit"), AttrValue::from("No-limit")), (AttrValue::from("pot_limit"), AttrValue::from("Pot-limit"))]}
                            onchange={pick(Field::Betting)} />
                    </div>
                </div>
                <div class="match-form-row three">
                    { self.view_number(ctx, "match-small-blind", "Small blind", Field::SmallBlind, "smallBlind", &self.form.small_blind, false, disabled) }
                    { self.view_number(ctx, "match-big-blind", "Big blind", Field::BigBlind, "bigBlind", &self.form.big_blind, false, disabled) }
                    <div class={classes!("lobby-field", self.field_error("maxPlayers").is_some().then_some("invalid"))}>
                        <label for="match-seats">{"Table size"}</label>
                        <LobbySelect id="match-seats" value={AttrValue::from(self.form.seats.clone())} disabled={disabled}
                            options={seats} onchange={pick(Field::Seats)} />
                        if let Some(error) = self.field_error("maxPlayers") {
                            <p class="lobby-field-error" role="alert">{error}</p>
                        }
                    </div>
                </div>
                { self.view_consent(ctx, disabled) }
                <label class="match-check">
                    <input type="checkbox" class="match-remember" checked={self.form.remember} disabled={disabled}
                        onchange={link.callback(|_: Event| Msg::ToggleRemember)} />
                    <span>{"Remember these settings for next time"}</span>
                </label>
            </>
        }
    }

    fn view_consent(&self, ctx: &Context<Self>, disabled: bool) -> Html {
        html! {
            <label class="match-check">
                <input type="checkbox" class="match-auto" checked={self.form.auto} disabled={disabled}
                    onchange={ctx.link().callback(|_: Event| Msg::ToggleAuto)} />
                <span>
                    {"Allow moving me to a busier table"}
                    <small>{"Only while you are alone at your table between hands: you and your chips move to a table with the same rules that has players. Off unless you tick it; you can change it at the table."}</small>
                </span>
            </label>
        }
    }

    fn view_dialog(&self, ctx: &Context<Self>) -> Html {
        let Some(dialog) = &self.dialog else { return html! {} };
        let link = ctx.link();
        let busy = self.busy.is_some();
        let close = link.callback(|_: MouseEvent| Msg::CloseDialog);
        let on_keydown = link.batch_callback(|event: KeyboardEvent| (event.key() == "Escape").then_some(Msg::CloseDialog));
        let wrap_to = |target: &NodeRef| {
            let target = target.clone();
            Callback::from(move |_: FocusEvent| focus_node(&target))
        };
        // Errors bound to an input of this dialog are shown at the input.
        let general_error = self.dialog_error.as_ref().filter(|(field, _)| {
            !field.as_deref().is_some_and(|field| match dialog {
                Dialog::Accept(_) => false,
                Dialog::Waitlist(_) => field == "buyIn",
                Dialog::Quick => matches!(field, "buyIn" | "smallBlind" | "bigBlind" | "maxPlayers"),
                Dialog::Queue => matches!(field, "buyIn" | "smallBlind" | "bigBlind" | "maxPlayers" | "startsAt"),
            })
        });
        let amount = chips(&self.form.buy_in).map(shown);
        let bankroll = ctx.props().bankroll;
        let bankroll_hint = (bankroll < i64::MAX).then(|| format!(" Your bankroll is {} chips.", format_chips(bankroll)));

        let (title, sub, body, submit_label, submit_class): (String, String, Html, String, &str) = match dialog {
            Dialog::Quick => (
                "Quick Seat".to_string(),
                "Seats you at once at a public cash table with exactly these rules, the busiest first.".to_string(),
                html! {
                    <>
                        { self.view_terms_form(ctx, busy) }
                        <p class="match-money" role="note">
                            { match &amount {
                                Some(amount) => format!("Confirming takes {} chips from your wallet now and puts them on the table as your stack.", amount),
                                None => "Confirming takes the buy-in from your wallet now and puts it on the table as your stack.".to_string(),
                            } }
                            { bankroll_hint.clone().unwrap_or_default() }
                        </p>
                        if self.no_match {
                            <div class="lobby-notice info in-dialog match-no-match" role="status">
                                <span class="lobby-notice-text">
                                    {"Nobody is playing at a public cash table with these settings right now, and Quick Seat only seats you where players already sit. Nothing was taken from your wallet. Change the settings, queue (you are offered a seat when one comes up, or a new table when another player wants the same game with the same buy-in), or open a table yourself and wait there."}
                                </span>
                                <span class="match-no-match-actions">
                                    <button type="button" class="lobby-btn secondary small match-queue-same-btn" disabled={busy}
                                        onclick={link.callback(|_: MouseEvent| Msg::QueueSame)}>
                                        { if self.busy == Some(Busy::Queue) { "Joining the queue…" } else { "Queue with these settings" } }
                                    </button>
                                    <button type="button" class="lobby-btn ghost small match-create-table-btn"
                                        disabled={busy || ctx.props().create_blocked.is_some()} title={ctx.props().create_blocked}
                                        onclick={link.callback(|_: MouseEvent| Msg::CreateTable)}>
                                        {"Create a table"}
                                    </button>
                                </span>
                            </div>
                        }
                    </>
                },
                match (&amount, self.busy == Some(Busy::Quick)) {
                    (_, true) => "Finding a seat…".to_string(),
                    (Some(amount), _) => format!("Sit down for {} chips", amount),
                    (None, _) => "Sit down".to_string(),
                },
                "match-confirm-quick-btn",
            ),
            Dialog::Queue => {
                let start_error = self.field_error("startsAt");
                (
                    "Queue for a game".to_string(),
                    "Waits for a public cash table with exactly these rules. Two players waiting for the same game with the same buy-in are offered a new table.".to_string(),
                    html! {
                        <>
                            { self.view_terms_form(ctx, busy) }
                            <div class="match-form-row">
                                <div class="lobby-field">
                                    <label for="match-when">{"Start"}</label>
                                    <LobbySelect id="match-when" value={AttrValue::from(self.form.when.clone())} disabled={busy}
                                        options={vec![(AttrValue::from("now"), AttrValue::from("As soon as possible")), (AttrValue::from("later"), AttrValue::from("At a time I choose"))]}
                                        onchange={link.callback(|value: String| Msg::Edit(Field::When, value))} />
                                </div>
                                if self.form.when == "later" {
                                    <div class={classes!("lobby-field", start_error.is_some().then_some("invalid"))}>
                                        <label for="match-starts-at">{"Start time (your local time)"}</label>
                                        <input id="match-starts-at" class="lobby-input" type="datetime-local" disabled={busy}
                                            value={self.form.starts_at.clone()}
                                            aria-invalid={start_error.is_some().to_string()}
                                            oninput={link.callback(|event: InputEvent| Msg::Edit(Field::StartsAt, input_value(&event)))} />
                                        if let Some(error) = start_error {
                                            <p class="lobby-field-error" role="alert">{error}</p>
                                        }
                                    </div>
                                }
                            </div>
                            <p class="match-money" role="note">
                                {"No chips are taken now. Matching runs for 30 minutes from the start. A request can be scheduled up to seven days ahead; that guarantees neither an opponent nor a start time. When a seat comes up it is held for you for up to a minute, and you decide then."}
                            </p>
                        </>
                    },
                    if self.busy == Some(Busy::Queue) { "Joining the queue…".to_string() } else { "Join the queue".to_string() },
                    "match-confirm-queue-btn",
                )
            }
            Dialog::Waitlist(target) => {
                let error = self.field_error("buyIn");
                (
                    format!("Waitlist for {}", target.name),
                    target.rules.clone(),
                    html! {
                        <>
                            <div class={classes!("lobby-field", error.is_some().then_some("invalid"))}>
                                <label for="match-buy-in">{"Buy-in when you get a seat (chips)"}</label>
                                <input ref={self.first_input.clone()} id="match-buy-in" class="lobby-input" type="text" inputmode="numeric"
                                    autocomplete="off" value={self.form.buy_in.clone()} disabled={busy}
                                    aria-invalid={error.is_some().to_string()}
                                    oninput={link.callback(|event: InputEvent| Msg::Edit(Field::BuyIn, input_value(&event)))} />
                                if let Some(error) = error {
                                    <p class="lobby-field-error" role="alert">{error}</p>
                                } else {
                                    <p class="lobby-hint">
                                        {format!("Between {} and {} chips.", format_chips(target.min_buy_in), format_chips(target.max_buy_in))}
                                        { bankroll_hint.clone().unwrap_or_default() }
                                    </p>
                                }
                            </div>
                            { self.view_consent(ctx, busy) }
                            <p class="match-money" role="note">
                                {"No chips are taken now. Seats are offered in the order players joined the list. When it is your turn the seat is held for you for up to a minute and you decide then. The request ends after 30 minutes."}
                            </p>
                        </>
                    },
                    if self.busy == Some(Busy::Queue) { "Joining…".to_string() } else { "Join the waitlist".to_string() },
                    "match-confirm-waitlist-btn",
                )
            }
            Dialog::Accept(ticket) => {
                let buy_in = shown(ticket.preferences.buy_in);
                let place = ticket.table_id.as_deref().map(|id| self.table_label(ctx, id)).unwrap_or_else(|| "the table".to_string());
                let left = self.status.as_ref().map(|status| status.seconds_until(ticket.expires_at, now())).unwrap_or(0);
                (
                    format!("Take the seat at {}?", place),
                    describe(&ticket.preferences),
                    html! {
                        <>
                            <p class="match-money" role="note">
                                {format!("Accepting takes {} chips from your wallet now and puts them on the table as your stack.", buy_in)}
                                { bankroll_hint.clone().unwrap_or_default() }
                            </p>
                            <p class="match-countdown">
                                if left > 0 {
                                    {"The seat is held for "}<strong class="match-clock" aria-hidden="true">{clock(left)}</strong>{" more."}
                                } else {
                                    {"The offer has run out."}
                                }
                            </p>
                            if ticket.preferences.auto_consolidate {
                                <p class="lobby-hint">{"You allowed moving this seat to a busier table while you are alone. You can change that at the table."}</p>
                            }
                        </>
                    },
                    if self.busy == Some(Busy::Accept) { "Taking the seat…".to_string() } else { format!("Accept for {} chips", buy_in) },
                    "match-confirm-accept-btn",
                )
            }
        };
        let is_accept = matches!(dialog, Dialog::Accept(_));
        let on_submit = {
            let link = link.clone();
            let kind = match dialog {
                Dialog::Quick => 0u8,
                Dialog::Accept(_) => 1,
                _ => 2,
            };
            Callback::from(move |event: SubmitEvent| {
                event.prevent_default();
                link.send_message(match kind {
                    0 => Msg::SubmitQuick,
                    1 => Msg::ConfirmAccept,
                    _ => Msg::SubmitQueue,
                });
            })
        };

        html! {
            <div class="lobby-overlay" onclick={close.clone()} onkeydown={on_keydown}>
                <form class="lobby-dialog match-dialog" role="dialog" aria-modal="true" aria-labelledby="match-dialog-title"
                    novalidate=true onsubmit={on_submit} onclick={|event: MouseEvent| event.stop_propagation()}>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.submit_button)}></span>
                    <header class="lobby-dialog-head">
                        <div>
                            <h3 id="match-dialog-title">{title}</h3>
                            <p class="lobby-dialog-sub">{sub}</p>
                        </div>
                        <button ref={self.close_button.clone()} type="button" class="lobby-dialog-close" aria-label="Close" disabled={busy} onclick={close.clone()}>{"×"}</button>
                    </header>
                    <div class="lobby-dialog-body">
                        if let Some((_, error)) = general_error {
                            <div class="lobby-notice error in-dialog match-dialog-error" role="alert">{error}</div>
                        }
                        {body}
                    </div>
                    <footer class="lobby-dialog-foot">
                        <button ref={ if is_accept { self.first_input.clone() } else { NodeRef::default() } }
                            type="button" class="lobby-btn ghost match-dialog-cancel" disabled={busy} onclick={close}>
                            { if is_accept { "Not now" } else { "Cancel" } }
                        </button>
                        <button ref={self.submit_button.clone()} type="submit" class={classes!("lobby-btn", "primary", submit_class)} disabled={busy}>
                            {submit_label}
                        </button>
                    </footer>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.close_button)}></span>
                </form>
            </div>
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form::from_terms(&Terms::default())
    }

    #[test]
    fn the_form_reads_whole_chip_amounts_only() {
        assert_eq!(form_terms(&form()).unwrap(), Terms::default());
        let mut edited = form();
        edited.buy_in = "1,500".to_string();
        assert_eq!(form_terms(&edited).unwrap().buy_in, 1500);
        for bad in ["", "abc", "12.5", "-5", "1e3", " "] {
            let mut edited = form();
            edited.buy_in = bad.to_string();
            assert_eq!(form_terms(&edited).unwrap_err().0, "buyIn", "{:?}", bad);
        }
        let mut edited = form();
        edited.small_blind = "5".to_string();
        assert_eq!(form_terms(&edited).unwrap_err().0, "bigBlind");
        edited.big_blind = "10".to_string();
        edited.buy_in = "9".to_string();
        assert_eq!(form_terms(&edited).unwrap_err().0, "buyIn");
        edited.buy_in = "10".to_string();
        assert!(form_terms(&edited).is_ok());
        edited.seats = "11".to_string();
        assert_eq!(form_terms(&edited).unwrap_err().0, "maxPlayers");
    }

    #[test]
    fn chips_parser() {
        assert_eq!(chips("100"), Some(100));
        assert_eq!(chips(" 1,000,000 "), Some(1_000_000));
        assert_eq!(chips("0"), Some(0));
        assert_eq!(chips("1 000"), None);
        assert_eq!(chips("+5"), None);
        assert_eq!(chips("99999999999999999999999"), None);
    }

    #[test]
    fn a_schedule_is_checked_against_the_servers_clock() {
        let server = 1_000_000_000.0;
        assert!(schedule_problem(f64::NAN, server).is_some());
        assert!(schedule_problem(server, server).is_some());
        assert!(schedule_problem(server - 1.0, server).is_some());
        assert_eq!(schedule_problem(server + 60_000.0, server), None);
        assert_eq!(schedule_problem(server + matchmaking::SCHEDULE_MAX_MS, server), None);
        assert!(schedule_problem(server + matchmaking::SCHEDULE_MAX_MS + 1.0, server).is_some());
    }
}
