use gloo_timers::callback::Interval;
use yew::prelude::*;
use yew_router::prelude::*;

use super::util::{chips_text, countdown, local_time, now_ms, ordinal, payout_summary, time_ago};
use crate::components::lobby::lobby_data::{
    note_rate_limit, polls_paused, rate_limit_pause_text, rate_limit_wait_ms, SupportQuery,
};
use crate::services::auth_service;
use crate::services::economy_service::{self as economy, EntryTickets};
use crate::services::tournament_service::{
    self as tournaments, display_name, error_text, EmailPreferences, Tournament, TournamentStatus,
    UNSTARTED_EXPIRY_MINUTES,
};
use crate::types::{AppRoute, User};
use crate::utils::format::chips;

/// How often the event is re-read while it can still change.
const POLL_MS: u32 = 5_000;

#[derive(Properties, PartialEq)]
pub struct TournamentPageProps {
    pub id: String,
}

/// Something the player asked to do with the event.
#[derive(Clone, PartialEq)]
pub enum Action {
    Register,
    /// Enter with this ticket (an item id of the player's inventory)
    /// instead of chips. Only ever sent by the player's own confirmation.
    RegisterWithTicket(String),
    Unregister,
    JoinWaitlist,
    Start,
    Pause,
    Resume,
    Remove(String),
    Cancel,
}

impl Action {
    /// Creator controls report their errors in the organiser panel.
    fn by_creator(&self) -> bool {
        matches!(
            self,
            Action::Start | Action::Pause | Action::Resume | Action::Remove(_) | Action::Cancel
        )
    }

    /// Chips may have moved between the bankroll and a hold.
    fn moves_chips(&self) -> bool {
        !matches!(self, Action::Pause | Action::Resume | Action::Start)
    }
}

/// `?season=<id>` on the club page opens that season.
#[derive(Clone, PartialEq, serde::Serialize)]
pub struct SeasonQuery {
    pub season: String,
}

pub enum Msg {
    Tick,
    Second,
    Loaded(Result<Tournament, String>),
    /// `(season id, league name, season name)` of a league game.
    League(String, String, String),
    NamesFound,
    Bankroll(Option<(i64, i64)>),
    RemindersLoaded(Result<EmailPreferences, String>),
    SetReminder(bool),
    ReminderSaved(Result<EmailPreferences, String>),
    Do(Action),
    Done(Action, Result<(), String>),
    /// `primo-club` with the club it is about, when the event names one.
    ClubChanged(Option<String>),
    /// The launch status changed: entry may switch on or off.
    StatusChanged,
    SetConsent(bool),
    ConfirmCancel(bool),
    ConfirmRemove(Option<String>),
    /// The player's tournament tickets (or why they could not be read).
    Tickets(Result<EntryTickets, String>),
    /// Show or hide the "use a ticket?" question.
    ConfirmTicket(bool),
    /// `(club id, club name)` of a community competition's clubs.
    Teams(Vec<(String, String)>),
}

pub struct TournamentPage {
    user: Option<User>,
    /// `(available, reserved)` chips, when the wallet could be read.
    bankroll: Option<(i64, i64)>,
    tournament: Option<Tournament>,
    load_error: Option<String>,
    not_found: bool,
    loading: bool,
    /// The action in flight.
    busy: Option<Action>,
    /// `(from the organiser panel, message)` for the last failed action.
    /// The third field: the refusal is not one the player can act on, so
    /// the support form is offered.
    action_error: Option<(bool, String, bool)>,
    /// Email opt-ins, read once the player is registered for a scheduled event.
    reminders: Option<EmailPreferences>,
    reminders_asked: bool,
    reminder_busy: bool,
    /// `(the email address must be verified first, message)`.
    reminder_error: Option<(bool, String)>,
    /// What the last successful action did, for a status line.
    action_note: Option<String>,
    /// `(season id, league, season)` once read, for a club's league game.
    league: Option<(String, String, String)>,
    league_asked: Option<String>,
    waitlist_consent: bool,
    confirm_cancel: bool,
    confirm_remove: Option<String>,
    /// The player's tickets, read for a public 100-chip tournament.
    tickets: Option<EntryTickets>,
    tickets_asked: bool,
    confirm_ticket: bool,
    /// This page registered the player with a ticket.
    ticket_entry: bool,
    /// Club names of a community competition, once read.
    teams: Vec<(String, String)>,
    teams_asked: bool,
    teams_tries: u8,
    now: f64,
    _poll: Interval,
    _clock: Interval,
    _status: Option<gloo_events::EventListener>,
    /// `primo-club`: the player's role or membership in a club changed.
    _club_listener: Option<gloo_events::EventListener>,
}

/// A backend refusal in the player's terms.
/// The second value is false for a refusal this page has no advice for.
fn friendly(action: &Action, message: String) -> (String, bool) {
    // A launch refusal (maintenance, freeze, switch, capacity) is already
    // the shared sentence and needs no further advice.
    if crate::services::status_service::CODES.iter().any(|code| crate::services::status_service::explain(code) == Some(message.as_str())) {
        return (message, true);
    }
    if tournaments::is_entry_text(&message) {
        return (message, true);
    }
    let text = match (action, message.as_str()) {
        (Action::RegisterWithTicket(_), "Already seated") => "You are already registered for this tournament. The ticket was not used.",
        (Action::RegisterWithTicket(_), "Seat unavailable") => "No place is available: the field is full, or registration is paused or closed. The ticket was not used.",
        (Action::RegisterWithTicket(_), "Registration closed") => "Registration is paused or closed. The ticket was not used and no chips were taken.",
        (Action::Register, "Already seated") => "You are already registered for this tournament.",
        (Action::JoinWaitlist, "Already seated") => "You are already registered or on the waiting list.",
        (Action::Register, "Seat unavailable") => {
            "No place is available: the field is full, or registration is paused or closed."
        }
        (Action::Register | Action::JoinWaitlist, "Registration closed") => {
            "Registration is paused or closed. Nothing was taken from your bankroll."
        }
        (Action::JoinWaitlist, "Waitlist unavailable") => {
            "The waiting list is not open right now: registration is paused, a place has just opened, or the waiting list is full."
        }
        (_, "Only the creator can manage registration") | (_, tournaments::ORGANISER_ONLY) => tournaments::ORGANISER_ONLY,
        (_, tournaments::CLUB_MANAGER_ONLY) => tournaments::CLUB_MANAGER_ONLY,
        (_, "Club membership required") => "Only active members of the club can do that. You are no longer one.",
        (_, "Tournament closed") => "This club tournament has ended.",
        (_, "Table not found") => "This tournament is no longer available to you. If it is a club event, you may no longer be a member of the club.",
        (Action::Register, text) if text.to_lowercase().contains("insufficient") => {
            "Your bankroll does not cover the buy-in."
        }
        _ => return (message, false),
    };
    (text.to_string(), true)
}

/// Chips per place if `entrants` players pay the buy-in: each share rounded
/// down, the leftover added to first place (the server's rule).
fn projected_prizes(tournament: &Tournament, entrants: u32) -> Vec<i64> {
    let pool = tournament.buy_in * entrants as i64;
    let shares: Vec<f64> = if tournament.prize_percentages.is_empty() {
        vec![100.0]
    } else {
        tournament.prize_percentages.clone()
    };
    let mut prizes: Vec<i64> = shares
        .iter()
        .map(|share| (pool as f64 * share / 100.0).floor() as i64)
        .collect();
    let leftover = pool - prizes.iter().sum::<i64>();
    if let Some(first) = prizes.first_mut() {
        *first += leftover;
    }
    prizes
}

impl TournamentPage {
    fn my_id(&self) -> String {
        self.user.as_ref().map(|user| user.id.to_string()).unwrap_or_default()
    }

    fn load(&mut self, ctx: &Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let id = ctx.props().id.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = tournaments::fetch_registrations(&id).await.map_err(error_text);
            link.send_message(Msg::Loaded(result));
        });
    }

    /// Re-read the wallet: a hold was taken or released, or prizes were paid.
    /// The page-header bankroll is refreshed from the same (cached) read.
    fn refresh_bankroll(&self, ctx: &Context<Self>, fresh: bool) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let bankroll = tournaments::bankroll(fresh).await;
            if fresh {
                let _ = auth_service::refresh_stored_user().await;
            }
            link.send_message(Msg::Bankroll(bankroll));
        });
    }

    /// Read the player's tournament tickets; `force` after anything that
    /// may have held or released one.
    fn read_tickets(&self, ctx: &Context<Self>, force: bool) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            link.send_message(Msg::Tickets(economy::entry_tickets(force).await));
        });
    }

    fn team_name(&self, club_id: &str) -> String {
        self.teams.iter().find(|(id, _)| id == club_id).map(|(_, name)| name.clone()).unwrap_or_else(|| "Club".to_string())
    }

    fn name(&self, player_id: &str) -> String {
        display_name(player_id)
    }
}

impl Component for TournamentPage {
    type Message = Msg;
    type Properties = TournamentPageProps;

    fn create(ctx: &Context<Self>) -> Self {
        let poll = {
            let link = ctx.link().clone();
            Interval::new(POLL_MS, move || link.send_message(Msg::Tick))
        };
        let clock = {
            let link = ctx.link().clone();
            Interval::new(1_000, move || link.send_message(Msg::Second))
        };
        let user = auth_service::stored_user();
        if let Some(user) = &user {
            tournaments::remember_name(&user.id.to_string(), &user.username);
        }
        let mut page = Self {
            user,
            bankroll: None,
            tournament: None,
            load_error: None,
            not_found: false,
            loading: false,
            busy: None,
            action_error: None,
            reminders: None,
            reminders_asked: false,
            reminder_busy: false,
            reminder_error: None,
            action_note: None,
            league: None,
            league_asked: None,
            waitlist_consent: false,
            confirm_cancel: false,
            confirm_remove: None,
            tickets: None,
            tickets_asked: false,
            confirm_ticket: false,
            ticket_entry: false,
            teams: Vec::new(),
            teams_asked: false,
            teams_tries: 0,
            now: now_ms(),
            _poll: poll,
            _clock: clock,
            _status: crate::components::lobby::lobby_data::on_launch_status(ctx.link().callback(|_| Msg::StatusChanged)),
            _club_listener: web_sys::window().map(|window| {
                let link = ctx.link().clone();
                gloo_events::EventListener::new(&window, crate::services::notification_service::CLUB_EVENT, move |event| {
                    let club = js_sys::Reflect::get(event, &"detail".into())
                        .ok()
                        .and_then(|detail| js_sys::Reflect::get(&detail, &"clubId".into()).ok())
                        .and_then(|club| club.as_string());
                    link.send_message(Msg::ClubChanged(club));
                })
            }),
        };
        page.load(ctx);
        page.refresh_bankroll(ctx, false);
        page
    }

    fn changed(&mut self, ctx: &Context<Self>, old: &Self::Properties) -> bool {
        if old.id != ctx.props().id {
            self.tournament = None;
            self.not_found = false;
            self.load_error = None;
            self.loading = false;
            self.load(ctx);
        }
        true
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::ClubChanged(club) => {
                // The player's role or membership changed in a club. For this
                // event's club (or when the page could not be opened, which a
                // new membership may have fixed) read the event again now:
                // `canManage` and access itself may be different.
                let ours = match &self.tournament {
                    Some(t) => t.club_id.is_some() && (club.is_none() || t.club_id == club),
                    None => self.not_found,
                };
                if ours {
                    self.not_found = false;
                    self.loading = false;
                    self.load(ctx);
                }
                false
            }
            Msg::Tick => {
                let settled = self.not_found
                    || self.tournament.as_ref().is_some_and(|t| t.status.is_over());
                if !settled && !polls_paused() && self.busy.is_none() {
                    self.load(ctx);
                }
                false
            }
            Msg::StatusChanged => true,
            Msg::Second => {
                self.now = now_ms();
                // Countdowns only run before the start.
                self.load_error.is_some()
                    || self
                        .tournament
                        .as_ref()
                        .is_some_and(|t| t.status == TournamentStatus::Registering)
            }
            Msg::League(season_id, league, season) => {
                self.league = Some((season_id, league, season));
                true
            }
            Msg::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(tournament) => {
                        self.load_error = None;
                        // A league game: read its season's names once, for the label.
                        if let (Some(club_id), Some(season_id)) = (tournament.club_id.clone(), tournament.season_id.clone()) {
                            if self.league_asked.as_deref() != Some(season_id.as_str()) {
                                self.league_asked = Some(season_id.clone());
                                self.league = None;
                                let link = ctx.link().clone();
                                wasm_bindgen_futures::spawn_local(async move {
                                    if let Ok(season) = crate::services::league_service::season(&club_id, &season_id).await {
                                        link.send_message(Msg::League(season_id, season.league, season.name));
                                    }
                                });
                            }
                        }
                        // A public 100-chip event: read the player's tickets once.
                        if tournament.takes_ticket() && tournament.status == TournamentStatus::Registering && !self.tickets_asked && self.user.is_some() {
                            self.tickets_asked = true;
                            self.read_tickets(ctx, false);
                        }
                        // A community competition: the clubs' names, once.
                        if let (Some(game), false) = (tournament.community_id.clone(), self.teams_asked) {
                            self.teams_asked = true;
                            let link = ctx.link().clone();
                            wasm_bindgen_futures::spawn_local(async move {
                                if let Ok(game) = crate::services::community_service::game(&game).await {
                                    let mut teams = Vec::new();
                                    for (id, name) in [(game.home, game.home_name), (game.away, game.away_name)] {
                                        if let (Some(id), Some(name)) = (id, name) {
                                            teams.push((id, name));
                                        }
                                    }
                                    link.send_message(Msg::Teams(teams));
                                } else {
                                    // Not read: the next refresh asks again.
                                    link.send_message(Msg::Teams(Vec::new()));
                                }
                            });
                        }
                        let before = self.tournament.as_ref().map(|t| t.status);
                        // Prizes are paid (or entries refunded) when it ends,
                        // and the buy-in leaves the bankroll when it starts.
                        // A waiting-list promotion also takes the buy-in.
                        let was_in = self.tournament.as_ref().map(|t| t.registered_me);
                        if before.is_some_and(|status| status != tournament.status)
                            || was_in.is_some_and(|was_in| was_in != tournament.registered_me)
                        {
                            self.refresh_bankroll(ctx, true);
                        }
                        let link = ctx.link().clone();
                        let snapshot = tournament.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let with_tables = snapshot.status.in_play();
                            if tournaments::resolve_names(&snapshot, with_tables).await {
                                link.send_message(Msg::NamesFound);
                            }
                        });
                        // The reminder control appears for a registered
                        // entrant of a scheduled event: read the opt-in once.
                        if !self.reminders_asked
                            && tournament.is_scheduled()
                            && tournament.registered_me
                            && tournament.status == TournamentStatus::Registering
                        {
                            self.reminders_asked = true;
                            let link = ctx.link().clone();
                            wasm_bindgen_futures::spawn_local(async move {
                                let result = tournaments::notification_preferences().await.map_err(error_text);
                                link.send_message(Msg::RemindersLoaded(result));
                            });
                        }
                        self.tournament = Some(tournament);
                    }
                    Err(error) => {
                        if error.to_lowercase().contains("not found") {
                            // Gone, or a club event the player may no longer
                            // see: nothing of it stays on screen.
                            self.tournament = None;
                            self.not_found = true;
                        } else {
                            // A 429 pauses the poll for the server's Retry-After.
                            note_rate_limit(&error);
                            self.load_error = Some(error);
                        }
                    }
                }
                true
            }
            Msg::NamesFound => true,
            Msg::RemindersLoaded(result) => {
                // Unreadable preferences simply leave the control out.
                self.reminders = result.ok();
                true
            }
            Msg::SetReminder(on) => {
                let Some(current) = self.reminders else { return false };
                if self.reminder_busy {
                    return false;
                }
                self.reminder_busy = true;
                self.reminder_error = None;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = tournaments::set_tournament_reminders(current, on).await.map_err(error_text);
                    link.send_message(Msg::ReminderSaved(result));
                });
                true
            }
            Msg::ReminderSaved(result) => {
                self.reminder_busy = false;
                match result {
                    Ok(saved) => self.reminders = Some(saved),
                    Err(error) => {
                        let unverified = error.to_lowercase().contains("verify your email");
                        self.reminder_error = Some((unverified, error));
                    }
                }
                true
            }
            Msg::Bankroll(bankroll) => {
                if bankroll.is_some() {
                    self.bankroll = bankroll;
                }
                self.user = auth_service::stored_user();
                true
            }
            Msg::Do(action) => {
                if self.busy.is_some() {
                    return false;
                }
                self.busy = Some(action.clone());
                self.action_error = None;
                self.action_note = None;
                self.confirm_cancel = false;
                self.confirm_remove = None;
                self.confirm_ticket = false;
                let id = ctx.props().id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = match &action {
                        Action::Register => tournaments::register(&id).await,
                        Action::RegisterWithTicket(ticket) => tournaments::register_with_ticket(&id, ticket).await,
                        Action::Unregister => tournaments::unregister(&id).await,
                        Action::JoinWaitlist => tournaments::join_waitlist(&id).await,
                        Action::Start => tournaments::start(&id).await,
                        Action::Pause => tournaments::pause(&id).await,
                        Action::Resume => tournaments::resume(&id).await,
                        Action::Remove(player_id) => tournaments::remove_player(&id, player_id).await,
                        Action::Cancel => tournaments::cancel(&id).await,
                    };
                    let result = result.map(|_| ()).map_err(|error| {
                        // A ticket entry that got no answer is not known to have failed.
                        if matches!(action, Action::RegisterWithTicket(_)) && crate::services::community_service::unanswered(&error) {
                            tournaments::TICKET_UNCLEAR_TEXT.to_string()
                        } else {
                            tournaments::action_error_text(error)
                        }
                    });
                    link.send_message(Msg::Done(action, result));
                });
                true
            }
            Msg::Done(action, result) => {
                self.busy = None;
                match result {
                    Ok(()) => {
                        let buy_in = self.tournament.as_ref().map(|t| t.buy_in).unwrap_or(0);
                        self.action_note = Some(match &action {
                            Action::Register => format!("You are registered. {} were reserved from your bankroll.", chips_text(buy_in)),
                            Action::RegisterWithTicket(_) => "You are registered with a ticket. Your available chips were not touched; the ticket is held until the tournament ends or you withdraw.".to_string(),
                            Action::Unregister if self.ticket_entry || self.tournament.as_ref().is_some_and(|t| t.takes_ticket()) && self.tickets.as_ref().is_some_and(|tickets| tickets.tickets.iter().any(|ticket| ticket.held)) => {
                                "You have withdrawn. Reserved chips are back in your bankroll, and a ticket used for this entry is back in your inventory with its original expiry.".to_string()
                            }
                            Action::Unregister => "You have withdrawn. Any reserved chips are back in your bankroll.".to_string(),
                            Action::JoinWaitlist => "You are on the waiting list.".to_string(),
                            Action::Start => "The tournament has started.".to_string(),
                            Action::Pause => "Registration is paused.".to_string(),
                            Action::Resume => "Registration is open again.".to_string(),
                            Action::Remove(player_id) => {
                                let queued = self.tournament.as_ref().is_some_and(|t| !t.is_entrant(player_id));
                                if queued {
                                    format!("{} was taken off the waiting list.", self.name(player_id))
                                } else {
                                    format!("{} was removed and their buy-in refunded.", self.name(player_id))
                                }
                            }
                            Action::Cancel => "The tournament was cancelled and every entry refunded.".to_string(),
                        });
                        self.waitlist_consent = false;
                        match &action {
                            Action::RegisterWithTicket(_) => self.ticket_entry = true,
                            Action::Unregister | Action::Cancel => self.ticket_entry = false,
                            _ => {}
                        }
                        if action.moves_chips() {
                            self.refresh_bankroll(ctx, true);
                        }
                        // The inventory changed, or may have: a ticket was held or released.
                        if self.tickets_asked && matches!(action, Action::RegisterWithTicket(_) | Action::Unregister | Action::Register) {
                            self.read_tickets(ctx, true);
                        }
                    }
                    Err(error) => {
                        // Never chips instead, never the same ticket again by
                        // itself: read what the server now holds and stop.
                        if matches!(action, Action::RegisterWithTicket(_)) {
                            // STORE_PAUSED: ticket use is off from now, whatever the re-read says later.
                            if error == crate::services::economy_service::STORE_PAUSED_TEXT {
                                if let Some(tickets) = self.tickets.as_mut() {
                                    tickets.enabled = false;
                                }
                            }
                            self.read_tickets(ctx, true);
                            self.refresh_bankroll(ctx, true);
                        }
                        let limited = rate_limit_wait_ms(&error).is_some();
                        let (text, known) = friendly(&action, error);
                        self.action_error = Some((action.by_creator(), text, !known && !limited));
                    }
                }
                // Either way the event may have changed under us.
                self.loading = false;
                self.load(ctx);
                true
            }
            Msg::Tickets(result) => {
                match result {
                    Ok(tickets) => self.tickets = Some(tickets),
                    // Without a readable inventory no ticket is offered.
                    Err(_) => self.tickets = None,
                }
                true
            }
            Msg::ConfirmTicket(on) => {
                self.confirm_ticket = on;
                true
            }
            Msg::Teams(teams) => {
                if teams.is_empty() {
                    self.teams_tries += 1;
                    self.teams_asked = self.teams_tries >= 5;
                    return false;
                }
                self.teams = teams;
                true
            }
            Msg::SetConsent(on) => {
                self.waitlist_consent = on;
                true
            }
            Msg::ConfirmCancel(on) => {
                self.confirm_cancel = on;
                true
            }
            Msg::ConfirmRemove(player_id) => {
                self.confirm_remove = player_id;
                true
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let back = html! {
            <Link<AppRoute> to={AppRoute::Tournaments} classes="tournament-back">{"‹ All tournaments"}</Link<AppRoute>>
        };
        let Some(t) = &self.tournament else {
            return html! {
                <div class="lobby-page tournaments-page tournament-detail">
                    {back}
                    if self.not_found {
                        <div class="rooms-empty" role="alert">
                            <h4>{"Tournament not found"}</h4>
                            <p>{"It may have been removed, or the link is incomplete."}</p>
                            <p class="tournament-club-only">{"If this is a club event, only active members of that club can open it: the server does not show a club's games to anyone else. Check your clubs, or ask a club manager for an invitation."}</p>
                            <Link<AppRoute> to={AppRoute::Tournaments} classes="lobby-btn primary">{"See all tournaments"}</Link<AppRoute>>
                            {" "}
                            <Link<AppRoute> to={AppRoute::Clubs} classes="lobby-btn secondary tournament-to-clubs">{"My clubs"}</Link<AppRoute>>
                        </div>
                    } else if let Some(error) = &self.load_error {
                        <div class="lobby-notice error inline" role="alert">
                            <span class="lobby-notice-text"><strong>{"Could not load the tournament. "}</strong>{ rate_limit_pause_text().map(|pause| format!("Too many requests. {}", pause)).unwrap_or_else(|| format!("{} Trying again every few seconds.", error)) }</span>
                        </div>
                    } else {
                        <p class="tournament-list-state" role="status" aria-busy="true">{"Loading tournament…"}</p>
                    }
                </div>
            };
        };

        let link = ctx.link();
        let my_id = self.my_id();
        let is_creator = t.is_creator(&my_id);
        // The creator, and for a club event every manager of the club.
        let can_manage = t.can_manage(&my_id);
        let back = match &t.club_id {
            Some(club_id) => html! {
                <Link<AppRoute> to={AppRoute::Club { id: club_id.clone() }} classes="tournament-back club-back">{"‹ Back to the club"}</Link<AppRoute>>
            },
            None if t.community_id.is_some() => html! {
                <Link<AppRoute> to={AppRoute::Community} classes="tournament-back club-back">{"‹ Back to Community"}</Link<AppRoute>>
            },
            None => back,
        };
        let registered_me = t.registered_me || t.is_entrant(&my_id);
        let status_class = match t.status {
            TournamentStatus::Registering => "registering",
            TournamentStatus::Running | TournamentStatus::Settling => "running",
            TournamentStatus::Completed => "completed",
            _ => "cancelled",
        };
        let busy = self.busy.is_some();
        let doing = |action: &Action| self.busy.as_ref() == Some(action);
        // Entry costs chips: off while tournaments are switched off, during
        // maintenance and while chip movements are frozen.
        let entry_blocked = crate::components::lobby::lobby_data::tournament_entry_blocked();
        let act = |action: Action| link.callback(move |_: MouseEvent| Msg::Do(action.clone()));
        let error_in = |creator_panel: bool| {
            self.action_error
                .as_ref()
                .filter(|(from_creator, _, _)| *from_creator == creator_panel)
                .map(|(_, message, support)| html! {
                    <div class="lobby-notice error inline tournament-action-error" role="alert">
                        <span class="lobby-notice-text">
                            {message}
                            if *support {
                                {" If this keeps happening, "}
                                <Link<AppRoute, SupportQuery> to={AppRoute::SupportNew} query={Some(SupportQuery::help())}
                                    classes="lobby-notice-link contact-support">{"contact support"}</Link<AppRoute, SupportQuery>>
                                {"."}
                            }
                        </span>
                    </div>
                })
                .unwrap_or_default()
        };

        // ------------------------------------------------------- state panel
        let state_panel = match t.status {
            TournamentStatus::Registering => {
                let bankroll = self.bankroll.map(|(available, _)| available);
                let short = bankroll.is_some_and(|bankroll| bankroll < t.buy_in);
                let bankroll_line = match self.bankroll {
                    Some((available, 0)) => format!("Your bankroll: {} chips.", chips(available)),
                    Some((available, reserved)) => format!(
                        "Your bankroll: {} chips available, {} reserved for entries and table stacks.",
                        chips(available),
                        chips(reserved)
                    ),
                    None => "Your bankroll could not be read; the server checks it when you register.".to_string(),
                };
                let body = if registered_me {
                    html! {
                        <>
                            <p class="tournament-state-line ok">
                                <strong>{"You are registered."}</strong>
                                {format!(" {} are reserved from your bankroll until the tournament ends or you withdraw.", chips_text(t.buy_in))}
                            </p>
                            <p class="lobby-hint">{bankroll_line}</p>
                            <div class="tournament-actions">
                                <button type="button" class="lobby-btn secondary tournament-unregister" disabled={busy} onclick={act(Action::Unregister)}>
                                    { if doing(&Action::Unregister) { "Withdrawing…" } else { "Unregister" } }
                                </button>
                            </div>
                            if let (true, Some(reminders)) = (t.is_scheduled(), self.reminders) {
                                <div class="tournament-reminder">
                                    <label class="filter-check">
                                        <input type="checkbox" id="tournament-reminder" checked={reminders.tournaments}
                                            disabled={self.reminder_busy} aria-describedby="tournament-reminder-hint"
                                            onchange={link.callback(|event: Event| {
                                                let input: web_sys::HtmlInputElement = event.target_unchecked_into();
                                                Msg::SetReminder(input.checked())
                                            })} />
                                        <span>{ if self.reminder_busy { "Saving…" } else { "Email me a reminder before my scheduled tournaments start" } }</span>
                                    </label>
                                    <p class="lobby-hint" id="tournament-reminder-hint">
                                        {"One email to your verified address about 15 minutes before the start, for every scheduled tournament you are registered in (not while its registration is paused). Delivery is not guaranteed, so keep an eye on the start time here."}
                                    </p>
                                    if let Some((unverified, error)) = &self.reminder_error {
                                        <p class="lobby-field-error tournament-reminder-error" role="alert">
                                            if *unverified {
                                                {"Reminders need a verified email address. "}
                                                <a href="/profile#email-verification" class="lobby-notice-link verify-email-link">{"Verify your email on your account page"}</a>
                                                {", then tick this again."}
                                            } else {
                                                {format!("Could not save the reminder setting: {}", error)}
                                            }
                                        </p>
                                    }
                                </div>
                            }
                        </>
                    }
                } else if t.waitlist_position > 0 {
                    html! {
                        <>
                            <p class="tournament-state-line">
                                <strong>{
                                    if t.waitlisted > 1 {
                                        format!("You are {} of {} on the waiting list.", ordinal(t.waitlist_position), t.waitlisted)
                                    } else {
                                        format!("You are {} on the waiting list.", ordinal(t.waitlist_position))
                                    }
                                }</strong>
                                {format!(" If a place opens, you are registered automatically and {} are reserved from your bankroll. Nothing is held until then.", chips_text(t.buy_in))}
                            </p>
                            <p class="lobby-hint">{bankroll_line}</p>
                            <div class="tournament-actions">
                                <button type="button" class="lobby-btn secondary tournament-unregister" disabled={busy} onclick={act(Action::Unregister)}>
                                    { if doing(&Action::Unregister) { "Leaving…" } else { "Leave the waiting list" } }
                                </button>
                            </div>
                        </>
                    }
                } else if t.paused {
                    html! {
                        <p class="tournament-state-line warn">
                            <strong>{"Registration is paused."}</strong>
                            {" The organiser has stopped new entries for now. Check back shortly."}
                        </p>
                    }
                } else if t.takes_waitlist() {
                    html! {
                        <>
                            <p class="tournament-state-line warn">
                                <strong>{"The field is full."}</strong>
                                {format!(" You can join the waiting list ({} waiting now). If someone withdraws before the start, the first in line takes the place.", t.waitlisted)}
                            </p>
                            <label class="filter-check tournament-consent">
                                <input type="checkbox" id="waitlist-consent" checked={self.waitlist_consent} disabled={busy}
                                    onchange={link.callback(|event: Event| {
                                        let input: web_sys::HtmlInputElement = event.target_unchecked_into();
                                        Msg::SetConsent(input.checked())
                                    })} />
                                <span>
                                    {format!("I agree that if a place opens, {} are taken from my bankroll automatically, without asking me again.", chips_text(t.buy_in))}
                                </span>
                            </label>
                            <p class="lobby-hint">
                                {bankroll_line}
                                if short { {" If your bankroll does not cover the buy-in when a place opens, you are skipped."} }
                            </p>
                            <div class="tournament-actions">
                                if let Some(reason) = entry_blocked {
                                    <p class="lobby-hint warning launch-blocked" role="status">{reason}</p>
                                }
                                <button type="button" class="lobby-btn primary tournament-waitlist" disabled={busy || !self.waitlist_consent || entry_blocked.is_some()}
                                    onclick={act(Action::JoinWaitlist)}>
                                    { if doing(&Action::JoinWaitlist) { "Joining…" } else { "Join the waiting list" } }
                                </button>
                                if !self.waitlist_consent {
                                    <span class="lobby-hint">{"Tick the box to continue."}</span>
                                }
                            </div>
                        </>
                    }
                } else if t.is_full() && t.is_scheduled() {
                    html! {
                        <p class="tournament-state-line warn tournament-queue-full">
                            <strong>{"The field and its waiting list are full."}</strong>
                            {" A place on the waiting list opens when someone ahead leaves it or is registered."}
                        </p>
                    }
                } else if t.is_full() {
                    html! {
                        <p class="tournament-state-line warn">
                            <strong>{"The field is full."}</strong>{" The tournament is about to start."}
                        </p>
                    }
                } else if !t.registration_open {
                    html! {
                        <p class="tournament-state-line warn"><strong>{"Registration is closed."}</strong></p>
                    }
                } else {
                    html! {
                        <>
                            <p class="tournament-state-line">
                                {format!("Registering reserves the {} buy-in from your bankroll. It is returned if you withdraw before the start or the tournament is cancelled.", chips_text(t.buy_in))}
                            </p>
                            <p class={classes!("lobby-hint", short.then_some("warning"))}>
                                {bankroll_line}
                                if short { {format!(" That is {} short of the buy-in.", chips_text(t.buy_in - bankroll.unwrap_or(0)))} }
                            </p>
                            <div class="tournament-actions">
                                if let Some(reason) = entry_blocked.clone() {
                                    <p class="lobby-hint warning launch-blocked" role="status">{reason}</p>
                                }
                                <button type="button" class="lobby-btn primary tournament-register" disabled={busy || short || entry_blocked.is_some()} onclick={act(Action::Register)}>
                                    { if doing(&Action::Register) { "Registering…".to_string() }
                                      else if short { "Not enough chips".to_string() }
                                      else { format!("Register for {} chips", chips(t.buy_in)) } }
                                </button>
                            </div>
                            { self.ticket_entry_view(ctx, t, busy, entry_blocked.is_some()) }
                        </>
                    }
                };
                html! {
                    <section class="tournament-panel tournament-registration" aria-label="Registration">
                        <h3>{"Registration"}</h3>
                        {body}
                        { error_in(false) }
                    </section>
                }
            }
            TournamentStatus::Running | TournamentStatus::Settling => {
                let playing = registered_me && !t.eliminated.contains(&my_id);
                let my_table = t.table_of(&my_id);
                html! {
                    <section class="tournament-panel tournament-live" aria-label="Play in progress">
                        <h3>{ if t.status == TournamentStatus::Settling { "Paying prizes" } else { "In play" } }</h3>
                        <dl class="tournament-facts live">
                            <div><dt>{"Level"}</dt><dd>{t.level.max(1)}</dd></div>
                            <div><dt>{"Blinds"}</dt><dd>{format!("{}/{}", chips(t.small_blind), chips(t.big_blind))}</dd></div>
                            <div><dt>{"Round"}</dt><dd>{t.hand_number}</dd></div>
                            <div><dt>{"Players left"}</dt><dd>{format!("{} of {}", t.players_left(), t.entrants.len())}</dd></div>
                        </dl>
                        <p class="tournament-state-line">
                            { if playing {
                                match my_table {
                                    Some(number) if t.tables.len() > 1 => format!("You are playing at table {}.", number),
                                    _ => "You are playing.".to_string(),
                                }
                            } else if registered_me {
                                "You have been knocked out. You can still watch.".to_string()
                            } else {
                                "You can watch the play.".to_string()
                            } }
                        </p>
                        <div class="tournament-actions">
                            <Link<AppRoute> to={AppRoute::Game { room_id: t.id.clone() }} classes="lobby-btn primary tournament-open-table">
                                { if playing { "Go to my table" } else { "Watch" } }
                            </Link<AppRoute>>
                        </div>
                        <h4 class="tournament-subhead">{format!("Tables ({})", t.tables.len())}</h4>
                        if t.tables.is_empty() {
                            <p class="lobby-hint">{"Tables are being set up."}</p>
                        } else {
                            <ul class="tournament-tables">
                                { for t.tables.iter().map(|table| html! {
                                    <li class={classes!("tournament-table", (my_table == Some(table.table_number)).then_some("mine"))}>
                                        <span class="tournament-table-name">{format!("Table {}", table.table_number)}</span>
                                        <span class="tournament-table-players">
                                            { for table.player_ids.iter().map(|id| html! {
                                                <span class={classes!("room-player-chip", (*id == my_id).then_some("me"))}>{self.name(id)}</span>
                                            }) }
                                        </span>
                                    </li>
                                }) }
                            </ul>
                        }
                        if !t.eliminated.is_empty() {
                            <h4 class="tournament-subhead">{format!("Knocked out ({})", t.eliminated.len())}</h4>
                            <p class="tournament-eliminated">
                                { t.eliminated.iter().map(|id| self.name(id)).collect::<Vec<_>>().join(", ") }
                            </p>
                        }
                    </section>
                }
            }
            TournamentStatus::Completed => {
                let mut finishes = t.finishes.clone();
                finishes.sort_by_key(|finish| finish.place);
                let mine = finishes.iter().find(|finish| finish.player_id == my_id);
                html! {
                    <section class="tournament-panel tournament-results" aria-label="Final standings">
                        <h3>{"Final standings"}</h3>
                        if let Some(winner) = &t.winner_id {
                            <p class="tournament-state-line ok">
                                <strong>{format!("{} won the tournament.", self.name(winner))}</strong>
                                if let Some(at) = t.finished_at { {format!(" Finished {}.", time_ago(at, self.now))} }
                            </p>
                        }
                        if let Some(finish) = mine {
                            <p class="tournament-state-line">
                                { if finish.prize > 0 {
                                    format!("You finished {} and won {}. The prize is in your bankroll.", ordinal(finish.place), chips_text(finish.prize))
                                } else {
                                    format!("You finished {}.", ordinal(finish.place))
                                } }
                            </p>
                            // The server credits XP and badges for a finish;
                            // the amounts are its to state, on the progress page.
                            <p class="lobby-hint tournament-progress-link">
                                {"Finishing a tournament counts toward your level and badges. "}
                                <Link<AppRoute> to={AppRoute::Progress}>{"See your progress"}</Link<AppRoute>>
                            </p>
                        }
                        if finishes.is_empty() {
                            <p class="lobby-hint">{"The server has not published the standings."}</p>
                        } else {
                            <table class="tournament-standings">
                                <thead><tr><th scope="col">{"Place"}</th><th scope="col">{"Player"}</th><th scope="col" class="num">{"Prize (chips)"}</th></tr></thead>
                                <tbody>
                                    { for finishes.iter().map(|finish| html! {
                                        <tr class={classes!((finish.player_id == my_id).then_some("mine"), (finish.place == 1).then_some("winner"))}>
                                            <td>{ordinal(finish.place)}</td>
                                            <td>
                                                {self.name(&finish.player_id)}
                                                if finish.player_id == my_id { <span class="player-row-you">{" (you)"}</span> }
                                            </td>
                                            <td class="num">{ if finish.prize > 0 { chips(finish.prize) } else { "–".to_string() } }</td>
                                        </tr>
                                    }) }
                                </tbody>
                            </table>
                        }
                        <div class="tournament-actions">
                            <Link<AppRoute> to={AppRoute::Tournaments} classes="lobby-btn secondary">{"Find another tournament"}</Link<AppRoute>>
                        </div>
                    </section>
                }
            }
            _ => html! {
                <section class="tournament-panel tournament-cancelled" aria-label="Cancelled">
                    <h3>{"Cancelled"}</h3>
                    <p class="tournament-state-line warn">
                        <strong>{"This tournament was cancelled before play."}</strong>
                        {" Every entry was refunded: reserved buy-ins are back in the players' bankrolls."}
                    </p>
                    <div class="tournament-actions">
                        <Link<AppRoute> to={AppRoute::Tournaments} classes="lobby-btn secondary">{"Find another tournament"}</Link<AppRoute>>
                    </div>
                </section>
            },
        };

        // ------------------------------------------------------- organiser
        let creator_panel = if can_manage && t.status == TournamentStatus::Registering {
            let start_reason = if t.is_scheduled() {
                Some("A scheduled tournament starts by itself at its start time.".to_string())
            } else if t.registered < t.min_players.max(2) {
                Some(format!("{} more player{} must register before it can start.",
                    t.min_players.max(2) - t.registered,
                    if t.min_players.max(2) - t.registered == 1 { "" } else { "s" }))
            } else {
                None
            };
            html! {
                <section class="tournament-panel tournament-organiser" aria-label="Organiser controls">
                    <h3>{"Organiser controls"}</h3>
                    if !is_creator {
                        <p class="lobby-hint tournament-club-manager-note">{"You manage this club, so you can run this event although another manager created it."}</p>
                    } else if !registered_me {
                        <p class="lobby-hint">{"You created this tournament but are not registered to play in it."}</p>
                    }
                    <div class="tournament-control">
                        <button type="button" class="lobby-btn primary tournament-start" disabled={busy || !t.can_start()} onclick={act(Action::Start)}>
                            { if doing(&Action::Start) { "Starting…" } else { "Start now" } }
                        </button>
                        <p class="lobby-hint">
                            { start_reason.unwrap_or_else(|| format!("Starts with the {} registered players. Nobody can enter after the start.", t.registered)) }
                        </p>
                    </div>
                    <div class="tournament-control">
                        if t.paused {
                            <button type="button" class="lobby-btn secondary tournament-resume" disabled={busy} onclick={act(Action::Resume)}>
                                { if doing(&Action::Resume) { "Resuming…" } else { "Resume registration" } }
                            </button>
                            <p class="lobby-hint">{"New entries and waiting-list promotions are stopped. Players can still withdraw."}</p>
                        } else {
                            <button type="button" class="lobby-btn secondary tournament-pause" disabled={busy} onclick={act(Action::Pause)}>
                                { if doing(&Action::Pause) { "Pausing…" } else { "Pause registration" } }
                            </button>
                            <p class="lobby-hint">
                                { if t.is_scheduled() { "Stops new entries and waiting-list promotions. The start time does not move." }
                                  else { "Stops new entries until you resume." } }
                            </p>
                        }
                    </div>
                    <div class="tournament-control">
                        if self.confirm_cancel {
                            <p class="tournament-confirm" role="alertdialog" aria-label="Confirm cancelling">
                                <span>{format!("Cancel \"{}\" and refund {}?", t.name, match t.registered { 0 => "nobody (no entries yet)".to_string(), 1 => "its 1 entrant".to_string(), n => format!("all {} entrants", n) })}</span>
                                <span class="tournament-confirm-buttons">
                                    <button type="button" class="lobby-btn danger tournament-cancel-confirm" disabled={busy} onclick={act(Action::Cancel)}>
                                        { if doing(&Action::Cancel) { "Cancelling…" } else { "Yes, cancel it" } }
                                    </button>
                                    <button type="button" class="lobby-btn ghost" disabled={busy} onclick={link.callback(|_: MouseEvent| Msg::ConfirmCancel(false))}>
                                        {"Keep it"}
                                    </button>
                                </span>
                            </p>
                        } else {
                            <button type="button" class="lobby-btn ghost danger tournament-cancel" disabled={busy}
                                onclick={link.callback(|_: MouseEvent| Msg::ConfirmCancel(true))}>
                                {"Cancel tournament"}
                            </button>
                            <p class="lobby-hint">{"Ends the tournament before play and refunds every entry. This cannot be undone."}</p>
                        }
                    </div>
                    { error_in(true) }
                </section>
            }
        } else {
            html! {}
        };

        // ------------------------------------------------------- facts
        let start_fact = match (t.starts_at, t.status) {
            (Some(at), TournamentStatus::Registering) if at > self.now => {
                format!("{} · in {}", local_time(at), countdown(at, self.now))
            }
            (Some(at), _) => local_time(at),
            (None, TournamentStatus::Registering) => {
                "When full, or when the organiser starts it".to_string()
            }
            (None, _) => "On demand".to_string(),
        };
        let expiry = match (t.starts_at, t.registration_closes_at, t.status) {
            (None, Some(closes), TournamentStatus::Registering) if closes > self.now => Some(format!(
                "If it has not started in {} (by {}), it is cancelled and entries are refunded.",
                countdown(closes, self.now),
                local_time(closes)
            )),
            (None, None, TournamentStatus::Registering) => Some(format!(
                "An on-demand tournament that has not started within {} minutes is cancelled and refunded.",
                UNSTARTED_EXPIRY_MINUTES
            )),
            (Some(_), _, TournamentStatus::Registering) => Some(format!(
                "At the start time it begins if at least {} players are registered; otherwise everyone is refunded.",
                t.min_players.max(2)
            )),
            _ => None,
        };
        let tables_when_full = t.max_players.div_ceil(t.seats_per_table.max(1));

        // ------------------------------------------------------- prizes
        let before_play = t.status == TournamentStatus::Registering;
        let current: Vec<i64> = if t.prizes.is_empty() { projected_prizes(t, t.registered) } else { t.prizes.clone() };
        let if_full = projected_prizes(t, t.max_players);
        let shares: Vec<f64> = if t.prize_percentages.is_empty() { vec![100.0] } else { t.prize_percentages.clone() };

        // ------------------------------------------------------- entrants
        let can_remove = can_manage && t.status == TournamentStatus::Registering;
        let remove_controls = |player_id: &String| {
            // The organiser leaves with Unregister, like anyone else.
            if !can_remove || *player_id == my_id {
                return html! {};
            }
            if self.confirm_remove.as_ref() == Some(player_id) {
                let id = player_id.clone();
                html! {
                    <span class="tournament-confirm-buttons" role="group" aria-label={format!("Remove {}?", self.name(player_id))}>
                        <button type="button" class="lobby-btn danger small tournament-remove-confirm" disabled={busy} onclick={act(Action::Remove(id))}>
                            { if doing(&Action::Remove(player_id.clone())) { "Removing…" } else { "Remove and refund" } }
                        </button>
                        <button type="button" class="lobby-btn ghost small" disabled={busy} onclick={link.callback(|_: MouseEvent| Msg::ConfirmRemove(None))}>{"Keep"}</button>
                    </span>
                }
            } else {
                let id = player_id.clone();
                html! {
                    <button type="button" class="lobby-btn ghost small tournament-remove" disabled={busy}
                        aria-label={format!("Remove {}", self.name(player_id))}
                        onclick={link.callback(move |_: MouseEvent| Msg::ConfirmRemove(Some(id.clone())))}>
                        {"Remove"}
                    </button>
                }
            }
        };
        let any_unnamed = t.entrants.iter().any(|id| tournaments::known_name(id).is_none());

        html! {
            <div class="lobby-page tournaments-page tournament-detail">
                {back}
                <header class="lobby-header tournament-head">
                    <div class="lobby-user-text">
                        <h2 class="lobby-welcome">{&t.name}</h2>
                        <p class="lobby-bankroll">
                            {format!("{} · {} tournament · {}", t.game_name(), t.betting_name(), payout_summary(t))}
                        </p>
                    </div>
                    <div class="tournament-badges" role="status">
                        <span class={classes!("tournament-badge", "large", status_class)}>{t.status.label()}</span>
                        if before_play && t.paused { <span class="tournament-badge paused">{"Registration paused"}</span> }
                        if before_play && t.is_full() { <span class="tournament-badge full">{"Full"}</span> }
                        if registered_me && !t.status.is_over() { <span class="tournament-badge mine">{"Registered"}</span> }
                        if is_creator { <span class="tournament-badge host">{"You are the organiser"}</span> }
                        else if can_manage { <span class="tournament-badge host club-manager">{"You manage this club event"}</span> }
                    </div>
                </header>

                if t.community_id.is_some() {
                    <p class="tournament-club-label tournament-community-label" role="note">
                        <span class="tournament-badge club">{"Club competition"}</span>
                        { if t.standings.len() > 1 {
                            " Only members of the two clubs can see, register for or watch this tournament; each club has half the places. Entry is with chips only. "
                        } else {
                            " Only members of the club can see, register for or watch this tournament. Entry is with chips only. "
                        } }
                        <Link<AppRoute> to={AppRoute::Community} classes="tournament-club-link">{"Open Community"}</Link<AppRoute>>
                    </p>
                }
                if let Some(club_id) = &t.club_id {
                    <p class="tournament-club-label" role="note">
                        <span class="tournament-badge club">{"Club event"}</span>
                        {" Only active members of the club can see, register for or watch this tournament. It is not in the public list, and its link opens for members only. "}
                        <Link<AppRoute> to={AppRoute::Club { id: club_id.clone() }} classes="tournament-club-link">{"Open the club"}</Link<AppRoute>>
                    </p>
                    if let Some(season_id) = &t.season_id {
                        <p class="tournament-club-label tournament-league-label" role="note">
                            <span class="tournament-badge club league">{"League game"}</span>
                            { match &self.league {
                                Some((known, league, season)) if known == season_id => format!(" {} · {}. ", league, season),
                                _ => " ".to_string(),
                            } }
                            {"This game is part of a club league season: when it finishes, its result counts toward the season's standings (league points, not chips). "}
                            <Link<AppRoute, SeasonQuery> to={AppRoute::Club { id: club_id.clone() }} query={Some(SeasonQuery { season: season_id.clone() })}
                                classes="tournament-club-link tournament-league-link">{"Season calendar and standings"}</Link<AppRoute, SeasonQuery>>
                        </p>
                    }
                }

                if let Some(error) = &self.load_error {
                    <div class="lobby-notice error inline" role="alert">
                        <span class="lobby-notice-text"><strong>{"Could not refresh. "}</strong>{ rate_limit_pause_text().map(|pause| format!("Too many requests. {}", pause)).unwrap_or_else(|| error.clone()) }{" Showing the last state that loaded."}</span>
                    </div>
                }
                if let Some(note) = &self.action_note {
                    <div class="lobby-notice success inline tournament-note" role="status">{note}</div>
                }

                <div class="tournament-grid">
                    <div class="tournament-main">
                        {state_panel}

                        if !t.standings.is_empty() {
                            <section class="tournament-panel tournament-teams" aria-label="Clubs">
                                <h3>{ if t.status == TournamentStatus::Completed { "Club result" } else { "Clubs" } }</h3>
                                <table class="tournament-team-table">
                                    <thead><tr><th scope="col">{"Club"}</th><th scope="col">{"Players"}</th><th scope="col">{"Points"}</th><th scope="col">{"Prizes (chips)"}</th></tr></thead>
                                    <tbody>
                                        { for t.standings.iter().map(|row| html! {
                                            <tr><th scope="row">{self.team_name(&row.club_id)}</th><td>{row.entrants}</td><td>{row.points}</td><td>{chips(row.prizes)}</td></tr>
                                        }) }
                                    </tbody>
                                </table>
                                <p class="lobby-hint">{"A club's points are the sum of its players' finishing places (first place earns the most) and are counted when the tournament ends. Points have no chip value; prizes go to the players who won them."}</p>
                            </section>
                        }
                        <section class="tournament-panel" aria-label={format!("Entrants ({} of {})", t.registered, t.max_players)}>
                            <h3>{format!("Entrants ({}/{})", t.registered, t.max_players)}</h3>
                            if t.entrants.is_empty() {
                                <p class="lobby-hint">
                                    { if t.status == TournamentStatus::Cancelled { "The field was refunded and cleared." } else { "Nobody has registered yet." } }
                                </p>
                            } else {
                                <ol class="tournament-entrants">
                                    { for t.entrants.iter().map(|id| {
                                        let out = t.eliminated.contains(id);
                                        html! {
                                            <li class={classes!("tournament-entrant", out.then_some("out"), (*id == my_id).then_some("me"))}>
                                                <span class="tournament-entrant-name">
                                                    {self.name(id)}
                                                    if *id == my_id { <span class="player-row-you">{" (you)"}</span> }
                                                </span>
                                                if let Some(team) = t.team_of(id) {
                                                    <span class="tournament-entrant-table tournament-entrant-team">{self.team_name(team)}</span>
                                                }
                                                if *id == t.creator_id { <span class="tournament-badge host">{"Organiser"}</span> }
                                                if out { <span class="tournament-badge cancelled">{"Out"}</span> }
                                                if t.status.in_play() && !out {
                                                    if let Some(number) = t.table_of(id) {
                                                        <span class="tournament-entrant-table">{format!("Table {}", number)}</span>
                                                    }
                                                }
                                                { remove_controls(id) }
                                            </li>
                                        }
                                    }) }
                                </ol>
                                if any_unnamed {
                                    <p class="lobby-hint">{"This is an older tournament: the server did not record every entrant's name, so some are shown by id."}</p>
                                }
                            }
                            if before_play && (t.waitlisted > 0 || t.waitlist.as_ref().is_some_and(|list| !list.is_empty())) {
                                <h4 class="tournament-subhead">{format!("Waiting list ({})", t.waitlisted.max(t.waitlist.as_ref().map(|list| list.len() as u32).unwrap_or(0)))}</h4>
                                if let Some(waitlist) = &t.waitlist {
                                    <ol class="tournament-entrants waitlist">
                                        { for waitlist.iter().map(|id| html! {
                                            <li class="tournament-entrant">
                                                <span class="tournament-entrant-name">{self.name(id)}</span>
                                                { remove_controls(id) }
                                            </li>
                                        }) }
                                    </ol>
                                } else {
                                    <p class="lobby-hint tournament-queue-note">
                                        { match (t.waitlisted, t.waitlist_position) {
                                            (1, 0) => "1 player is waiting for a place.".to_string(),
                                            (count, 0) => format!("{} players are waiting for a place.", count),
                                            (1, _) => "You are the only player waiting.".to_string(),
                                            (count, position) => format!("{} players are waiting; you are {} in line.", count, ordinal(position)),
                                        } }
                                        {" Only the organiser can see who is waiting."}
                                    </p>
                                }
                            }
                        </section>
                    </div>

                    <div class="tournament-side">
                        {creator_panel}

                        <section class="tournament-panel" aria-label="Details">
                            <h3>{"Details"}</h3>
                            <dl class="tournament-facts">
                                <div><dt>{"Buy-in"}</dt><dd>{chips_text(t.buy_in)}</dd></div>
                                <div><dt>{"Starting stack"}</dt><dd>{chips_text(t.buy_in)}</dd></div>
                                <div><dt>{"Start"}</dt><dd class="tournament-start-fact">{start_fact}</dd></div>
                                <div><dt>{"Players"}</dt><dd>{format!("{} to {} ({} registered)", t.min_players.max(2), t.max_players, t.registered)}</dd></div>
                                <div><dt>{"Tables"}</dt><dd>{format!("{} seats each, up to {} table{}", t.seats_per_table, tables_when_full, if tables_when_full == 1 { "" } else { "s" })}</dd></div>
                                <div><dt>{ if before_play { "Starting blinds" } else { "Blinds now" } }</dt><dd>{format!("{}/{}", chips(t.small_blind), chips(t.big_blind))}</dd></div>
                                <div><dt>{"Levels"}</dt><dd>{format!("Blinds double every {} round{}", t.hands_per_level.max(1), if t.hands_per_level == 1 { "" } else { "s" })}</dd></div>
                                <div><dt>{"Organiser"}</dt><dd>{ if is_creator { "You".to_string() } else { self.name(&t.creator_id) } }</dd></div>
                            </dl>
                            if let Some(expiry) = expiry {
                                <p class="lobby-hint tournament-expiry">{expiry}</p>
                            }
                            <p class="lobby-hint">{"No fees, rebuys or late entry. You cannot cash out early."}</p>
                        </section>

                        <section class="tournament-panel" aria-label="Prizes">
                            <h3>{format!("Prizes · pool {} chips", chips(t.prize_pool))}</h3>
                            <table class="tournament-standings prizes">
                                <thead>
                                    <tr>
                                        <th scope="col">{"Place"}</th>
                                        <th scope="col" class="num">{"Share"}</th>
                                        <th scope="col" class="num">{ if before_play { "Now (chips)" } else { "Chips" } }</th>
                                        if before_play { <th scope="col" class="num">{"If full (chips)"}</th> }
                                    </tr>
                                </thead>
                                <tbody>
                                    { for shares.iter().enumerate().map(|(index, share)| html! {
                                        <tr>
                                            <td>{ordinal(index as u32 + 1)}</td>
                                            <td class="num">{format!("{}%", share)}</td>
                                            <td class="num">{chips(current.get(index).copied().unwrap_or(0))}</td>
                                            if before_play { <td class="num">{chips(if_full.get(index).copied().unwrap_or(0))}</td> }
                                        </tr>
                                    }) }
                                </tbody>
                            </table>
                            <p class="lobby-hint">{"Each prize is rounded down to whole chips; leftover chips go to first place."}</p>
                        </section>
                    </div>
                </div>
            </div>
        }
    }
}

impl TournamentPage {
    /// "Use a ticket": offered only for a public 100-chip tournament, only
    /// while ticket entry is on, and only when the player holds a ticket no
    /// other entry is using. It is a separate, explicit choice with its own
    /// confirmation; the chips button never uses a ticket and a refused
    /// ticket never becomes a chip entry.
    fn ticket_entry_view(&self, ctx: &Context<Self>, t: &Tournament, busy: bool, blocked: bool) -> Html {
        let link = ctx.link();
        if !t.takes_ticket() {
            return html! {};
        }
        let Some(tickets) = &self.tickets else {
            return html! {};
        };
        let held = tickets.tickets.iter().filter(|ticket| ticket.held).count();
        // The ticket that ends first is used first.
        let mut free: Vec<_> = tickets.free().collect();
        free.sort_by(|a, b| a.expires.unwrap_or(f64::MAX).partial_cmp(&b.expires.unwrap_or(f64::MAX)).unwrap_or(std::cmp::Ordering::Equal));
        let Some(next) = free.first() else {
            return if held > 0 {
                html! { <p class="lobby-hint tournament-ticket-none">{"Your tournament ticket is in use for another entry, so it cannot be used here."}</p> }
            } else {
                html! {}
            };
        };
        if !tickets.enabled {
            return html! { <p class="lobby-hint warning tournament-ticket-paused" role="status">{format!("You hold a tournament ticket. {}", economy::STORE_PAUSED_TEXT)}</p> };
        }
        let count = free.len();
        let expiry = next.expires.map(|at| format!(" It is valid until {}.", local_time(at))).unwrap_or_default();
        let using = matches!(self.busy, Some(Action::RegisterWithTicket(_)));
        let ticket = next.id.clone();
        html! {
            <div class="tournament-ticket-entry">
                <p class="tournament-state-line">
                    { if count == 1 { "You hold 1 tournament ticket.".to_string() } else { format!("You hold {} tournament tickets.", count) } }
                    {" A ticket covers this 100-chip buy-in instead of your chips."}{expiry}
                </p>
                if self.confirm_ticket {
                    <div class="tournament-confirm tournament-ticket-confirm" role="group" aria-label="Use a ticket">
                        <span>{"Use 1 ticket for this entry? Your available chips are not touched. If you withdraw before the start, or the tournament is cancelled, the ticket comes back with the same expiry."}</span>
                        <span class="tournament-actions">
                            <button type="button" class="lobby-btn primary tournament-ticket-go" disabled={busy || blocked}
                                onclick={link.callback(move |_: MouseEvent| Msg::Do(Action::RegisterWithTicket(ticket.clone())))}>{"Use 1 ticket"}</button>
                            <button type="button" class="lobby-btn ghost" disabled={busy} onclick={link.callback(|_: MouseEvent| Msg::ConfirmTicket(false))}>{"Keep my ticket"}</button>
                        </span>
                    </div>
                } else {
                    <div class="tournament-actions">
                        <button type="button" class="lobby-btn secondary tournament-ticket-use" disabled={busy || blocked} onclick={link.callback(|_: MouseEvent| Msg::ConfirmTicket(true))}>
                            { if using { "Registering with a ticket…" } else { "Use a ticket instead" } }
                        </button>
                    </div>
                }
            </div>
        }
    }
}
