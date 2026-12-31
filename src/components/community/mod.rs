// Community games (Phase 8D): `/community` (friend groups, their home
// games, and the club competitions the player can see) and the
// "Competitions" section of a club page.
//
// One board, two views: without a club it is the whole page; with a club
// it lists that club's competitions and lets its managers propose one.
//
// Nothing here is optimistic. Every change is one request sent by one
// click (the destructive ones after a confirmation); afterwards the
// dashboard is read again and shows what the server now says. A request
// that got no answer is never sent again by the page: the list is read
// again and the player decides. Tickets stay in memory; they are sent only
// in the body of the request they are for.
//
// Opening a game creates no seat and moves no chips: sitting down happens
// on the ordinary table page, registering on the ordinary tournament page.
use gloo_events::EventListener;
use gloo_timers::callback::Interval;
use serde_json::Value;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::lobby::lobby_data::{self, Friend};
use crate::services::api;
use crate::services::community_service::{
    self as community, Dashboard, Doing, Failure, Game, GameAction, Group, Kind, NightDraft, Role, Roster, Ticket, TicketAction,
};
use crate::services::league_service::{self as leagues, LocalTime, TemplateDraft};
use crate::services::notification_service::INBOX_EVENT;
use crate::types::{AppRoute, PokerError};

/// Pages read for a club's competitions (50 games each).
const CLUB_PAGES: usize = 4;
const DST_NOTE: &str = "The games keep their clock time in that time zone through daylight-saving changes. A time skipped when clocks go forward moves forward by the change; a time that happens twice when clocks go back uses the first. In a month without the chosen day, the game is on the month's last day. The exact dates are the server's: you see them in the list once the games are created.";

/// The club whose competitions are shown.
#[derive(Clone, PartialEq)]
pub struct ClubScope {
    pub id: String,
    pub name: String,
    /// Owner or manager: may propose, open and cancel.
    pub can_manage: bool,
}

#[derive(Properties, PartialEq)]
pub struct BoardProps {
    #[prop_or_default]
    pub club: Option<ClubScope>,
}

/// `/community`.
#[function_component(CommunityPage)]
pub fn community_page() -> Html {
    html! {
        <div class="sp-page cl-page cm-page">
            <header class="sp-header">
                <div>
                    <h1>{"Community"}</h1>
                    <p class="sp-sub">{"Friend groups and their home games, and competitions between clubs. Only the people of a group or club can see its games. Chips are play money."}</p>
                </div>
            </header>
            <CommunityBoard />
        </div>
    }
}

#[derive(Properties, PartialEq)]
pub struct ClubCompetitionsProps {
    pub club_id: String,
    pub club_name: String,
    pub can_manage: bool,
}

/// The "Competitions" section of a club page.
#[function_component(ClubCompetitions)]
pub fn club_competitions(props: &ClubCompetitionsProps) -> Html {
    let club = ClubScope { id: props.club_id.clone(), name: props.club_name.clone(), can_manage: props.can_manage };
    html! { <CommunityBoard club={Some(club)} /> }
}

/// One request, as the player asked for it.
#[derive(Clone, PartialEq)]
pub enum Action {
    CreateGroup(String),
    UseTicket { group: String, name: String, action: TicketAction, ticket: Ticket, who: Option<String> },
    Invite { group: String, ids: Vec<String>, role: Role },
    Archive { group: String, name: String },
    Night { body: Value, scheduled: bool },
    Compete { body: Value, versus: bool },
    Game { id: String, name: String, action: GameAction, revision: i64 },
    Move { id: String, revision: i64, first_local: String, zone: String },
    Open { id: String, home_game: bool },
    Close { id: String },
}

impl Action {
    fn doing(&self) -> Doing {
        match self {
            Action::CreateGroup(_) => Doing::CreateGroup,
            Action::UseTicket { action, .. } => match action {
                TicketAction::Accept => Doing::Accept,
                TicketAction::Decline => Doing::Decline,
                TicketAction::Leave => Doing::Leave,
                TicketAction::Revoke => Doing::Revoke,
            },
            Action::Invite { .. } => Doing::Invite,
            Action::Archive { .. } => Doing::Archive,
            Action::Night { .. } => Doing::CreateNight,
            Action::Compete { .. } => Doing::CreateCompetition,
            Action::Game { action, .. } => match action {
                GameAction::Cancel => Doing::Cancel,
                GameAction::Approve => Doing::Approve,
                GameAction::Decline => Doing::DeclineChallenge,
            },
            Action::Move { .. } => Doing::Move,
            Action::Open { .. } => Doing::Open,
            Action::Close { .. } => Doing::Close,
        }
    }

    /// Whether this request makes something new (a repeat would make two).
    fn creates(&self) -> bool {
        matches!(self, Action::CreateGroup(_) | Action::Night { .. } | Action::Compete { .. } | Action::Invite { .. })
    }

    /// Send it; the answer is what to tell the player.
    async fn run(&self) -> Result<String, PokerError> {
        match self {
            Action::CreateGroup(name) => {
                community::create_group(name).await?;
                Ok(format!("The group \"{}\" was created. Open it to invite friends.", name.trim()))
            }
            Action::UseTicket { group, name, action, ticket, who } => {
                let receipt = community::use_ticket(group, *action, ticket).await?;
                let mut text = match (action, who) {
                    (TicketAction::Accept, _) => format!("You joined {}.", name),
                    (TicketAction::Decline, _) => format!("You declined the invitation to {}.", name),
                    (TicketAction::Leave, _) => format!("You left {}.", name),
                    (TicketAction::Revoke, Some(who)) => format!("{} no longer has access to {}.", who, name),
                    (TicketAction::Revoke, None) => format!("Access to {} was withdrawn.", name),
                };
                if !receipt.synchronized {
                    text.push_str(" The change is saved, but an open table of the group has not confirmed it yet; that table checks access again at its next activity.");
                }
                Ok(text)
            }
            Action::Invite { group, ids, role } => {
                let count = community::invite(group, ids, *role).await?;
                Ok(match (count, role) {
                    (1, Role::Viewer) => "1 friend was invited to watch.".to_string(),
                    (1, _) => "1 friend was invited to play.".to_string(),
                    (count, Role::Viewer) => format!("{} friends were invited to watch.", count),
                    (count, _) => format!("{} friends were invited to play.", count),
                })
            }
            Action::Archive { group, name } => {
                community::archive(group).await?;
                Ok(format!("{} was archived. Its scheduled games were cancelled.", name))
            }
            Action::Night { body, scheduled } => {
                let created = community::create_night(body).await?;
                Ok(match (scheduled, created.occurrences.len()) {
                    (false, _) => "The home game was created. It can be opened now; opening seats nobody and moves no chips.".to_string(),
                    (true, 1) => "1 night was scheduled.".to_string(),
                    (true, count) => format!("{} nights were scheduled.", count),
                })
            }
            Action::Compete { body, versus } => {
                community::create_competition(body).await?;
                Ok(if *versus {
                    "The challenge was sent. It is scheduled once an owner or manager of the other club approves it.".to_string()
                } else {
                    "The competition was created. Open it when the club is ready to register.".to_string()
                })
            }
            Action::Game { id, name, action, revision } => {
                community::act(id, *action, *revision).await?;
                Ok(match action {
                    GameAction::Cancel => format!("{} was cancelled.", name),
                    GameAction::Approve => format!("You approved {}. The host club can open it now.", name),
                    GameAction::Decline => format!("You declined {}.", name),
                })
            }
            Action::Move { id, revision, first_local, zone } => {
                community::move_night(id, *revision, first_local, zone).await?;
                Ok("The night was moved. Everyone in the group is told.".to_string())
            }
            Action::Open { id, home_game } => {
                community::open(id).await?;
                Ok(if *home_game {
                    "The table is open. Nobody is seated yet: sit down on the table page.".to_string()
                } else {
                    "The competition is open. Players register on its tournament page.".to_string()
                })
            }
            Action::Close { id } => {
                community::close_table(id).await?;
                Ok("The table was closed.".to_string())
            }
        }
    }
}

/// A request that is only sent after the player confirmed it.
#[derive(Clone, PartialEq)]
pub struct Confirm {
    title: String,
    text: String,
    button: &'static str,
    action: Action,
}

#[derive(Clone, PartialEq)]
enum Note {
    None,
    Good(String),
    Bad(String),
}

#[derive(Clone, PartialEq)]
struct MoveDraft {
    game: String,
    revision: i64,
    first_local: String,
    zone: String,
}

pub enum Msg {
    Refresh,
    Loaded(u32, Result<Dashboard, PokerError>),
    ShowMore,
    Tick,
    Ask(Confirm),
    Dismiss,
    Send(Action),
    Done(Action, Result<String, Failure>),
    ToggleGroup(String),
    RosterLoaded(String, Result<Roster, PokerError>),
    FriendsLoaded(Result<Vec<Friend>, String>),
    Pick(String),
    InviteRole(String),
    SubmitInvite,
    GroupName(String),
    SubmitGroup,
    NightOpen(String),
    NightClose,
    NightEdit(fn(&mut NightDraft, String), String),
    SubmitNight,
    MoveOpen(String),
    MoveClose,
    MoveEdit(bool, String),
    SubmitMove,
    TogglePast,
    ProposeToggle,
    ProposeEdit(fn(&mut TemplateDraft, String), String),
    ProposeVersus(bool),
    ProposeOpponent(String),
    SubmitPropose,
}

pub struct CommunityBoard {
    me: String,
    /// The club of the club view ("" on the page).
    own_club: String,
    zone: String,
    zones: Vec<String>,
    dashboard: Option<Dashboard>,
    load_error: Option<String>,
    loading: bool,
    /// A refresh was asked for while one was running.
    again: bool,
    generation: u32,
    /// Dashboard pages on screen.
    pages: usize,
    busy: bool,
    note: Note,
    confirm: Option<Confirm>,
    show_past: bool,
    // Groups
    open_group: Option<String>,
    roster: Option<Result<Roster, String>>,
    friends: Option<Result<Vec<Friend>, String>>,
    picked: Vec<String>,
    invite_role: Role,
    group_name: String,
    group_error: Option<String>,
    // Home-game form
    night: Option<(String, NightDraft)>,
    night_submitted: bool,
    night_refused: Option<(String, String)>,
    moving: Option<MoveDraft>,
    move_error: Option<String>,
    // Competition form (club view)
    proposing: bool,
    proposal: TemplateDraft,
    versus: bool,
    opponent: String,
    propose_submitted: bool,
    propose_refused: Option<(String, String)>,
    _listeners: Vec<EventListener>,
    _clock: Interval,
}

fn input_value(event: &InputEvent) -> String {
    event.target_unchecked_into::<HtmlInputElement>().value()
}

fn select_value(event: &Event) -> String {
    event.target_unchecked_into::<HtmlSelectElement>().value()
}

/// One labelled input with its hint or error.
#[allow(clippy::too_many_arguments)]
fn field(id: &str, label: &str, kind: &str, value: &str, error: Option<String>, hint: Option<&str>, list: Option<&str>, oninput: Callback<InputEvent>) -> Html {
    let error_id = format!("{}-error", id);
    let hint_id = format!("{}-hint", id);
    let described = match (&error, hint) {
        (Some(_), _) => Some(error_id.clone()),
        (None, Some(_)) => Some(hint_id.clone()),
        _ => None,
    };
    let inputmode = (kind == "number").then_some("numeric");
    let kind = if kind == "number" { "text" } else { kind };
    html! {
        <div class={classes!("lobby-field", error.is_some().then_some("invalid"))}>
            <label for={id.to_string()}>{label}</label>
            <input id={id.to_string()} class="lobby-input" type={kind.to_string()} value={value.to_string()} list={list.map(str::to_string)}
                {inputmode} autocomplete="off" aria-invalid={error.is_some().to_string()} aria-describedby={described} {oninput} />
            if let Some(message) = &error {
                <p class="lobby-field-error" id={error_id} role="alert">{message}</p>
            } else if let Some(hint) = hint {
                <p class="lobby-hint" id={hint_id}>{hint}</p>
            }
        </div>
    }
}

fn chips(amount: i64) -> String {
    leagues::group(amount)
}

impl CommunityBoard {
    fn now() -> f64 {
        js_sys::Date::now()
    }

    fn reload(&mut self, ctx: &Context<Self>) {
        if self.loading {
            self.again = true;
            return;
        }
        self.loading = true;
        self.generation += 1;
        let generation = self.generation;
        let (pages, all) = match ctx.props().club {
            Some(_) => (CLUB_PAGES, true),
            None => (self.pages.max(1), false),
        };
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let mut held: Option<Dashboard> = None;
            let mut result = Ok(());
            for page in 0..pages {
                match community::dashboard(page * community::PAGE_SIZE).await {
                    Ok(next) => {
                        let more = next.has_more;
                        match held.as_mut() {
                            Some(held) => held.merge(next),
                            None => held = Some(next),
                        }
                        if !more || (!all && page + 1 == pages) {
                            break;
                        }
                    }
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
            }
            link.send_message(Msg::Loaded(generation, result.map(|_| held.unwrap_or_default())));
        });
    }

    fn load_roster(&mut self, ctx: &Context<Self>, group: String, owner: bool) {
        let link = ctx.link().clone();
        let id = group.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = community::roster(&id).await;
            link.send_message(Msg::RosterLoaded(id, result));
        });
        if owner && !matches!(self.friends, Some(Ok(_))) {
            let link = ctx.link().clone();
            wasm_bindgen_futures::spawn_local(async move {
                let result = match lobby_data::load_social().await {
                    Ok(Some(social)) => Ok(social.friends),
                    Ok(None) => Ok(Vec::new()),
                    Err(error) => Err(lobby_data::error_text(error)),
                };
                link.send_message(Msg::FriendsLoaded(result));
            });
        }
    }

    fn send(&mut self, ctx: &Context<Self>, action: Action) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.note = Note::None;
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = action.run().await.map_err(|error| community::failure(&error, action.doing()));
            link.send_message(Msg::Done(action, result));
        });
    }

    fn group_role(&self, id: &str) -> Option<Role> {
        self.dashboard.as_ref().and_then(|dashboard| dashboard.group(id)).filter(|group| !group.is_invitation()).map(|group| group.role)
    }

    fn night_problems(&self) -> community::FieldErrors {
        match &self.night {
            Some((_, draft)) => {
                let zone = draft.time_zone.trim();
                let zone_ok = leagues::zone_known(zone);
                let now_there = zone_ok.then(|| leagues::zone_time(Self::now(), zone)).flatten();
                draft.problems(now_there, zone_ok)
            }
            None => Vec::new(),
        }
    }

    fn night_error(&self, field: &str, problems: &community::FieldErrors) -> Option<String> {
        if let Some((refused, text)) = &self.night_refused {
            let shown = match refused.as_str() {
                "schedule" | "frequency" => "endsOn",
                other => other,
            };
            if shown == field {
                return Some(text.clone());
            }
        }
        self.night_submitted.then(|| problems.iter().find(|(name, _)| *name == field).map(|(_, text)| text.clone())).flatten()
    }

    fn propose_problems(&self) -> leagues::FieldErrors {
        let mut problems = self.proposal.problems();
        if self.versus {
            let opponent = self.opponent.trim();
            if opponent.eq_ignore_ascii_case(&self.own_club) {
                problems.push(("opponentId", "That is this club's own ID. Enter the ID of the club you want to challenge.".to_string()));
            } else if !community::is_uuid(opponent) {
                problems.push(("opponentId", "Enter the other club's ID: 36 letters and digits with dashes. A join code does not work here and should not be shared for this.".to_string()));
            }
            let max = self.proposal.max_players.trim().parse::<i64>().ok();
            if max.is_some_and(|max| max % 2 != 0) {
                problems.push(("maxPlayers", "A competition between two clubs needs an even number of places: each club gets half".to_string()));
            }
        }
        problems
    }

    fn propose_error(&self, field: &str, problems: &leagues::FieldErrors) -> Option<String> {
        if let Some((refused, text)) = &self.propose_refused {
            if refused == field {
                return Some(text.clone());
            }
        }
        self.propose_submitted.then(|| problems.iter().find(|(name, _)| *name == field).map(|(_, text)| text.clone())).flatten()
    }
}

impl Component for CommunityBoard {
    type Message = Msg;
    type Properties = BoardProps;

    fn create(ctx: &Context<Self>) -> Self {
        let me = api::session_get::<Value>(api::USER_KEY)
            .and_then(|user| user.get("id").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        let mut listeners = Vec::new();
        if let Some(window) = web_sys::window() {
            let link = ctx.link().clone();
            listeners.push(EventListener::new(&window, INBOX_EVENT, move |_| link.send_message(Msg::Refresh)));
            if let Some(document) = window.document() {
                let link = ctx.link().clone();
                let watched = document.clone();
                listeners.push(EventListener::new(&document, "visibilitychange", move |_| {
                    if !watched.hidden() {
                        link.send_message(Msg::Refresh);
                    }
                }));
            }
        }
        let clock = {
            let link = ctx.link().clone();
            Interval::new(20_000, move || link.send_message(Msg::Tick))
        };
        let zone = leagues::browser_zone();
        let mut board = Self {
            me,
            own_club: ctx.props().club.as_ref().map(|club| club.id.clone()).unwrap_or_default(),
            zone,
            zones: leagues::zone_names(),
            dashboard: None,
            load_error: None,
            loading: false,
            again: false,
            generation: 0,
            pages: 1,
            busy: false,
            note: Note::None,
            confirm: None,
            show_past: false,
            open_group: None,
            roster: None,
            friends: None,
            picked: Vec::new(),
            invite_role: Role::Player,
            group_name: String::new(),
            group_error: None,
            night: None,
            night_submitted: false,
            night_refused: None,
            moving: None,
            move_error: None,
            proposing: false,
            proposal: TemplateDraft { max_players: "8".to_string(), seats_per_table: "8".to_string(), ..TemplateDraft::default() },
            versus: false,
            opponent: String::new(),
            propose_submitted: false,
            propose_refused: None,
            _listeners: listeners,
            _clock: clock,
        };
        board.reload(ctx);
        board
    }

    fn changed(&mut self, ctx: &Context<Self>, old: &Self::Properties) -> bool {
        if ctx.props().club.as_ref().map(|club| &club.id) != old.club.as_ref().map(|club| &club.id) {
            self.dashboard = None;
            self.own_club = ctx.props().club.as_ref().map(|club| club.id.clone()).unwrap_or_default();
            self.reload(ctx);
        }
        true
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::Refresh => {
                self.reload(ctx);
                false
            }
            Msg::Tick => self.dashboard.is_some(),
            Msg::Loaded(generation, result) => {
                if generation != self.generation {
                    return false;
                }
                self.loading = false;
                match result {
                    Ok(dashboard) => {
                        // A group that is gone closes its panel and forms.
                        if let Some(open) = &self.open_group {
                            if !dashboard.my_groups().iter().any(|group| &group.id == open) {
                                self.open_group = None;
                                self.roster = None;
                                self.night = None;
                            }
                        }
                        if let Some(moving) = &self.moving {
                            let still = dashboard.games.iter().find(|game| game.id == moving.game);
                            if !still.is_some_and(|game| game.can_move(Self::now()) && game.revision == moving.revision) {
                                self.moving = None;
                            }
                        }
                        self.dashboard = Some(dashboard);
                        self.load_error = None;
                        if let Some(group) = self.open_group.clone() {
                            let owner = self.group_role(&group) == Some(Role::Owner);
                            self.load_roster(ctx, group, owner);
                        }
                    }
                    Err(error) => self.load_error = Some(community::failure(&error, Doing::Reading).text),
                }
                if self.again {
                    self.again = false;
                    self.reload(ctx);
                }
                true
            }
            Msg::ShowMore => {
                self.pages += 1;
                self.reload(ctx);
                true
            }
            Msg::Ask(confirm) => {
                self.confirm = Some(confirm);
                true
            }
            Msg::Dismiss => {
                self.confirm = None;
                true
            }
            Msg::Send(action) => {
                self.confirm = None;
                self.send(ctx, action);
                true
            }
            Msg::Done(action, result) => {
                self.busy = false;
                match result {
                    Ok(text) => {
                        self.note = Note::Good(text);
                        match &action {
                            Action::CreateGroup(_) => self.group_name.clear(),
                            Action::Invite { .. } => self.picked.clear(),
                            Action::Night { .. } => {
                                self.night = None;
                                self.night_submitted = false;
                            }
                            Action::Compete { .. } => {
                                self.proposing = false;
                                self.propose_submitted = false;
                                self.proposal.name.clear();
                                self.opponent.clear();
                            }
                            Action::Move { .. } => self.moving = None,
                            Action::UseTicket { action: TicketAction::Leave, .. } | Action::Archive { .. } => {
                                self.open_group = None;
                                self.roster = None;
                            }
                            _ => {}
                        }
                    }
                    Err(failure) => {
                        let mut text = failure.text.clone();
                        if failure.no_answer && action.creates() {
                            text.push_str(" The list below was read again: check whether it is already there before you send it again.");
                        } else if failure.stale {
                            text.push_str(" The list below was read again.");
                        }
                        let named = failure.field.clone().filter(|_| failure.code.as_deref() == Some("INVALID_COMMUNITY_INPUT"));
                        match (&action, named) {
                            (Action::Night { .. }, Some(field)) if field != "body" && field != "groupId" => self.night_refused = Some((field, failure.text.clone())),
                            (Action::Compete { .. }, Some(field)) if field == "opponentId" => self.propose_refused = Some((field, failure.text.clone())),
                            (Action::CreateGroup(_), Some(field)) if field == "name" => self.group_error = Some(failure.text.clone()),
                            (Action::Move { .. }, Some(_)) => self.move_error = Some(failure.text.clone()),
                            _ => {}
                        }
                        self.note = Note::Bad(text);
                    }
                }
                // What is shown is what the server now says (the open
                // group's roster follows the dashboard).
                self.reload(ctx);
                true
            }
            Msg::ToggleGroup(id) => {
                if self.open_group.as_deref() == Some(id.as_str()) {
                    self.open_group = None;
                    self.roster = None;
                } else {
                    let owner = self.group_role(&id) == Some(Role::Owner);
                    self.open_group = Some(id.clone());
                    self.roster = None;
                    self.picked.clear();
                    self.night = None;
                    self.load_roster(ctx, id, owner);
                }
                true
            }
            Msg::RosterLoaded(id, result) => {
                if self.open_group.as_deref() != Some(id.as_str()) {
                    return false;
                }
                self.roster = Some(result.map_err(|error| community::failure(&error, Doing::Reading).text));
                true
            }
            Msg::FriendsLoaded(result) => {
                self.friends = Some(result);
                true
            }
            Msg::Pick(id) => {
                match self.picked.iter().position(|held| held == &id) {
                    Some(index) => {
                        self.picked.remove(index);
                    }
                    None => self.picked.push(id),
                }
                true
            }
            Msg::InviteRole(role) => {
                self.invite_role = Role::from_wire(&role);
                true
            }
            Msg::SubmitInvite => {
                if let Some(group) = self.open_group.clone() {
                    if !self.picked.is_empty() && self.picked.len() <= community::INVITE_MAX {
                        self.send(ctx, Action::Invite { group, ids: self.picked.clone(), role: self.invite_role });
                    }
                }
                true
            }
            Msg::GroupName(name) => {
                self.group_name = name;
                self.group_error = None;
                true
            }
            Msg::SubmitGroup => {
                match community::validate_name(&self.group_name) {
                    Err(text) => self.group_error = Some(text),
                    Ok(()) => self.send(ctx, Action::CreateGroup(self.group_name.clone())),
                }
                true
            }
            Msg::NightOpen(group) => {
                self.night = Some((group, NightDraft::new(self.zone.clone())));
                self.night_submitted = false;
                self.night_refused = None;
                true
            }
            Msg::NightClose => {
                self.night = None;
                true
            }
            Msg::NightEdit(apply, value) => {
                if let Some((_, draft)) = self.night.as_mut() {
                    apply(draft, value);
                }
                self.night_refused = None;
                true
            }
            Msg::SubmitNight => {
                self.night_submitted = true;
                if self.night_problems().is_empty() {
                    if let Some((group, draft)) = &self.night {
                        if let Some(body) = draft.body(group) {
                            self.send(ctx, Action::Night { body, scheduled: draft.scheduled });
                        }
                    }
                }
                true
            }
            Msg::MoveOpen(id) => {
                let game = self.dashboard.as_ref().and_then(|dashboard| dashboard.games.iter().find(|game| game.id == id));
                if let Some(game) = game {
                    let zone = if leagues::zone_known(&game.zone) && game.zone != "UTC" { game.zone.clone() } else { self.zone.clone() };
                    let first_local = leagues::zone_time(game.starts, &zone).map(|time| time.input_value()).unwrap_or_default();
                    self.moving = Some(MoveDraft { game: id, revision: game.revision, first_local, zone });
                    self.move_error = None;
                }
                true
            }
            Msg::MoveClose => {
                self.moving = None;
                true
            }
            Msg::MoveEdit(zone, value) => {
                if let Some(moving) = self.moving.as_mut() {
                    if zone {
                        moving.zone = value;
                    } else {
                        moving.first_local = value;
                    }
                }
                self.move_error = None;
                true
            }
            Msg::SubmitMove => {
                if let Some(moving) = self.moving.clone() {
                    let zone = moving.zone.trim().to_string();
                    let now_there = leagues::zone_time(Self::now(), &zone);
                    match (LocalTime::parse(&moving.first_local), leagues::zone_known(&zone), now_there) {
                        (_, false, _) => self.move_error = Some("Choose a time zone from the list, for example America/New_York.".to_string()),
                        (None, _, _) => self.move_error = Some("Enter the new date and time.".to_string()),
                        (Some(time), _, Some(now)) if time.minutes() <= now.minutes() => self.move_error = Some("The new time must be in the future.".to_string()),
                        (Some(time), _, _) => self.send(ctx, Action::Move { id: moving.game, revision: moving.revision, first_local: time.input_value(), zone }),
                    }
                }
                true
            }
            Msg::TogglePast => {
                self.show_past = !self.show_past;
                true
            }
            Msg::ProposeToggle => {
                self.proposing = !self.proposing;
                self.propose_submitted = false;
                self.propose_refused = None;
                true
            }
            Msg::ProposeEdit(apply, value) => {
                apply(&mut self.proposal, value);
                self.propose_refused = None;
                true
            }
            Msg::ProposeVersus(versus) => {
                self.versus = versus;
                self.propose_refused = None;
                true
            }
            Msg::ProposeOpponent(value) => {
                self.opponent = value;
                self.propose_refused = None;
                true
            }
            Msg::SubmitPropose => {
                self.propose_submitted = true;
                if let (true, Some(club)) = (self.propose_problems().is_empty(), ctx.props().club.clone()) {
                    if let Some(tournament) = self.proposal.body() {
                        let opponent = self.versus.then(|| self.opponent.trim().to_lowercase());
                        let body = community::competition_body(&club.id, opponent.as_deref(), tournament);
                        self.send(ctx, Action::Compete { body, versus: self.versus });
                    }
                }
                true
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let club = ctx.props().club.as_ref();
        let link = ctx.link();
        let Some(dashboard) = &self.dashboard else {
            return match &self.load_error {
                Some(error) => html! {
                    <div class="sp-state-box" role="alert" data-testid="cm-failed">
                        <p>{format!("Could not load this: {}", error)}</p>
                        <button type="button" class="btn btn-secondary" onclick={link.callback(|_| Msg::Refresh)}>{"Try again"}</button>
                    </div>
                },
                None => html! {
                    <div class="sp-state-box" role="status">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Loading…"}</p>
                    </div>
                },
            };
        };
        let now = Self::now();
        let shown: Vec<&Game> = dashboard
            .games
            .iter()
            .filter(|game| match club {
                Some(club) => game.home.as_deref() == Some(club.id.as_str()) || game.away.as_deref() == Some(club.id.as_str()),
                None => true,
            })
            .collect();
        let (past, current): (Vec<&Game>, Vec<&Game>) = shown.into_iter().partition(|game| game.is_over());
        let mut current = current;
        // Open first, then the soonest.
        current.sort_by(|a, b| b.is_open().cmp(&a.is_open()).then(a.starts.partial_cmp(&b.starts).unwrap_or(std::cmp::Ordering::Equal)));

        let note = match &self.note {
            Note::None => html! {},
            Note::Good(text) => html! { <p class="form-status success" role="status" data-testid="cm-note">{text}</p> },
            Note::Bad(text) => html! { <p class="form-status failure" role="alert" data-testid="cm-note">{text}</p> },
        };
        let stale = self.load_error.as_ref().map(|error| html! {
            <p class="form-status failure" role="alert" data-testid="cm-stale">{format!("This could not be refreshed ({}). What you see may be out of date.", error)}</p>
        });
        let refresh = html! {
            <button type="button" class="btn btn-secondary cl-small" data-testid="cm-refresh" disabled={self.loading} onclick={link.callback(|_| Msg::Refresh)}>
                { if self.loading { "Refreshing…" } else { "Refresh" } }
            </button>
        };
        let games_title = if club.is_some() { "Competitions" } else { "Games" };
        let empty_text = match club {
            Some(club) if club.can_manage => "No competitions yet. Propose one inside the club, or challenge another club.",
            Some(_) => "No competitions yet. The club's owner or managers can propose one.",
            None => "No games yet. A group's owner creates its home games; club competitions appear here once your club takes part.",
        };
        let games = html! {
            <section class="cl-card cm-games" aria-labelledby="cm-games-title" data-testid="cm-games">
                <div class="cm-head">
                    <h2 id="cm-games-title">{games_title}</h2>
                    {refresh}
                </div>
                if club.is_none() {
                    <p class="sp-sub">{format!("Times are shown in your time zone ({}). Opening a game seats nobody and moves no chips.", self.zone)}</p>
                }
                { for stale }
                if current.is_empty() {
                    <p class="sp-sub" data-testid="cm-games-empty">{empty_text}</p>
                } else {
                    <ul class="cl-list cm-list" data-testid="cm-games-list">
                        { for current.iter().map(|game| self.game_row(ctx, dashboard, game, now)) }
                    </ul>
                }
                if !past.is_empty() {
                    <button type="button" class="btn btn-secondary cl-small" data-testid="cm-past-toggle" aria-expanded={self.show_past.to_string()}
                        onclick={link.callback(|_| Msg::TogglePast)}>
                        { if self.show_past { "Hide finished and cancelled".to_string() } else { format!("Show finished and cancelled ({})", past.len()) } }
                    </button>
                    if self.show_past {
                        <ul class="cl-list cm-list cm-past" data-testid="cm-past-list">
                            { for past.iter().map(|game| self.game_row(ctx, dashboard, game, now)) }
                        </ul>
                    }
                }
                if club.is_none() && dashboard.has_more {
                    <button type="button" class="btn btn-secondary" data-testid="cm-more" disabled={self.loading} onclick={link.callback(|_| Msg::ShowMore)}>{"Show more"}</button>
                }
            </section>
        };
        let dialog = self.confirm.clone().map(|question| {
            let action = question.action.clone();
            html! {
                <ConfirmDialog title={question.title} text={question.text} button={question.button}
                    cancel={link.callback(|_| Msg::Dismiss)} go={link.callback(move |_| Msg::Send(action.clone()))} />
            }
        });
        match club {
            // `lobby-page club-host` lends the lobby's form styles without its layout.
            Some(club) => html! {
                <div class="lobby-page club-host">
                    <div class="cm-board cm-club" data-testid="cm-club">
                        {games}
                        {note}
                        { self.propose_section(ctx, club) }
                        { for dialog }
                    </div>
                </div>
            },
            None => html! {
                <div class="lobby-page club-host">
                    <div class="cm-board">
                        { self.invitations(ctx, dashboard) }
                        {note}
                        {games}
                        { self.groups(ctx, dashboard) }
                        { for dialog }
                    </div>
                </div>
            },
        }
    }
}

impl CommunityBoard {
    fn invitations(&self, ctx: &Context<Self>, dashboard: &Dashboard) -> Html {
        let invitations = dashboard.invitations();
        if invitations.is_empty() {
            return html! {};
        }
        let link = ctx.link();
        html! {
            <section class="cl-card" aria-labelledby="cm-invitations-title">
                <h2 id="cm-invitations-title">{"Invitations"}</h2>
                <ul class="cl-list" data-testid="cm-invitations">
                    { for invitations.iter().map(|group| {
                        let answer = |action: TicketAction| {
                            group.ticket.clone().map(|ticket| {
                                let action = Action::UseTicket { group: group.id.clone(), name: group.name.clone(), action, ticket, who: None };
                                link.callback(move |_: MouseEvent| Msg::Send(action.clone()))
                            })
                        };
                        let what = match group.role {
                            Role::Viewer => "to watch its games (viewers cannot take a seat)",
                            _ => "to play in its games",
                        };
                        html! {
                            <li key={group.id.clone()} class="cl-row">
                                <span class="cl-row-name">{&group.name}</span>
                                <span class="cl-row-text">{format!("{} invites you {}.", group.owner_name, what)}</span>
                                <span class="cl-row-actions">
                                    if let (Some(accept), Some(decline)) = (answer(TicketAction::Accept), answer(TicketAction::Decline)) {
                                        <button type="button" class="btn btn-primary cl-small" disabled={self.busy} onclick={accept}>
                                            {"Accept"}<span class="sr-only">{format!(" the invitation to {}", group.name)}</span>
                                        </button>
                                        <button type="button" class="btn btn-secondary cl-small" disabled={self.busy} onclick={decline}>
                                            {"Decline"}<span class="sr-only">{format!(" the invitation to {}", group.name)}</span>
                                        </button>
                                    } else {
                                        <span class="sp-sub">{"This invitation cannot be answered from here. Refresh the page."}</span>
                                    }
                                </span>
                            </li>
                        }
                    }) }
                </ul>
            </section>
        }
    }

    fn game_row(&self, ctx: &Context<Self>, dashboard: &Dashboard, game: &Game, now: f64) -> Html {
        let link = ctx.link();
        let kind = game.kind();
        let settings = &game.settings;
        let group = game.circle.as_deref().and_then(|circle| dashboard.group(circle));
        let role = group.filter(|group| !group.is_invitation()).map(|group| group.role);
        let (state_class, state_text) = game.state_label(now);
        let who = match kind {
            Kind::HomeGame => match group {
                Some(group) => format!("Home game · {}", group.name),
                None => "Home game".to_string(),
            },
            Kind::ClubCompetition => format!("Club competition · {}", game.home_name.clone().unwrap_or_else(|| "club".to_string())),
            Kind::ClubChallenge => format!(
                "{} vs {}",
                game.home_name.clone().unwrap_or_else(|| "Host club".to_string()),
                game.away_name.clone().unwrap_or_else(|| "other club".to_string())
            ),
        };
        let rules = match kind {
            Kind::HomeGame => format!(
                "{} · buy-in {}–{} chips · big blind {} · {} seats",
                settings.game_words(),
                chips(settings.min_buy_in),
                chips(settings.max_buy_in),
                chips(settings.big_blind),
                settings.max_players
            ),
            Kind::ClubCompetition => format!("{} tournament · buy-in {} chips · up to {} players", settings.game_words(), chips(settings.buy_in), settings.max_players),
            Kind::ClubChallenge => format!(
                "{} tournament · buy-in {} chips · {} for each club",
                settings.game_words(),
                chips(settings.buy_in),
                match settings.max_players / 2 {
                    1 => "1 place".to_string(),
                    places => format!("{} places", places),
                }
            ),
        };
        let live = game.summary.as_ref().filter(|_| game.is_open()).map(|summary| match kind {
            Kind::HomeGame => format!("{} seated · {} watching · hand {}", summary.players, summary.spectators, summary.hand_number),
            _ => format!("{} · {} watching", if summary.status.is_empty() { "open".to_string() } else { summary.status.replace('_', " ") }, summary.spectators),
        });
        let standings = game.summary.as_ref().filter(|summary| !summary.standings.is_empty() && summary.status == "completed").map(|summary| {
            let name = |team: &str| {
                if game.home.as_deref() == Some(team) {
                    game.home_name.clone().unwrap_or_else(|| "Host club".to_string())
                } else if game.away.as_deref() == Some(team) {
                    game.away_name.clone().unwrap_or_else(|| "Other club".to_string())
                } else {
                    "Club".to_string()
                }
            };
            html! {
                <table class="cm-standings" data-testid="cm-standings">
                    <caption>{"Team result. Points are for finishing places and have no chip value."}</caption>
                    <thead><tr><th scope="col">{"Club"}</th><th scope="col">{"Players"}</th><th scope="col">{"Points"}</th><th scope="col">{"Prizes (chips)"}</th></tr></thead>
                    <tbody>
                        { for summary.standings.iter().map(|row| html! {
                            <tr><th scope="row">{name(&row.team_id)}</th><td>{row.entrants}</td><td>{row.points}</td><td>{chips(row.prizes)}</td></tr>
                        }) }
                    </tbody>
                </table>
            }
        });

        let name = settings.name.clone();
        let ask = |title: String, text: String, button: &'static str, action: Action| {
            link.callback(move |_: MouseEvent| Msg::Ask(Confirm { title: title.clone(), text: text.clone(), button, action: action.clone() }))
        };
        let act = |action: GameAction| Action::Game { id: game.id.clone(), name: name.clone(), action, revision: game.revision };
        let mut actions: Vec<Html> = Vec::new();
        if game.can_respond && game.state == "proposed" {
            let approve = act(GameAction::Approve);
            actions.push(html! {
                <button type="button" class="btn btn-primary cl-small" data-testid="cm-approve" disabled={self.busy} onclick={link.callback(move |_| Msg::Send(approve.clone()))}>
                    {"Approve"}<span class="sr-only">{format!(" {}", name)}</span>
                </button>
            });
            actions.push(html! {
                <button type="button" class="btn btn-secondary cl-small" data-testid="cm-decline" disabled={self.busy}
                    onclick={ask(format!("Decline {}?", name), "The challenge is cancelled for both clubs. This cannot be undone; the other club would have to propose it again.".to_string(), "Decline challenge", act(GameAction::Decline))}>
                    {"Decline"}<span class="sr-only">{format!(" {}", name)}</span>
                </button>
            });
        }
        let may_open = match kind {
            Kind::HomeGame => role.map_or(true, Role::can_sit),
            _ => game.can_manage,
        };
        if game.can_open_now(now) && may_open {
            let open = Action::Open { id: game.id.clone(), home_game: kind == Kind::HomeGame };
            actions.push(html! {
                <button type="button" class="btn btn-primary cl-small" data-testid="cm-open" disabled={self.busy} onclick={link.callback(move |_| Msg::Send(open.clone()))}>
                    { if game.state == "opening" { "Finish opening" } else if kind == Kind::HomeGame { "Open table" } else { "Open registration" } }
                    <span class="sr-only">{format!(" for {}", name)}</span>
                </button>
            });
        } else if game.can_open_now(now) {
            actions.push(html! { <span class="sp-sub">{ if kind == Kind::HomeGame { "You can watch once the owner or a player opens the table." } else { "A manager of the host club opens registration." } }</span> });
        }
        if game.is_open() || (game.state == "closed" && kind != Kind::HomeGame) {
            actions.push(match kind {
                Kind::HomeGame => html! {
                    <Link<AppRoute> to={AppRoute::Game { room_id: game.id.clone() }} classes="btn btn-primary cl-small">
                        { if role == Some(Role::Viewer) { "Watch table" } else { "Go to table" } }
                        <span class="sr-only">{format!(" of {}", name)}</span>
                    </Link<AppRoute>>
                },
                _ => html! {
                    <Link<AppRoute> to={AppRoute::Tournament { id: game.id.clone() }} classes="btn btn-primary cl-small">
                        { if game.is_open() { "Tournament page" } else { "Results" } }
                        <span class="sr-only">{format!(" of {}", name)}</span>
                    </Link<AppRoute>>
                },
            });
        }
        if kind == Kind::HomeGame && game.is_open() && game.can_manage && game.summary.as_ref().is_some_and(|summary| summary.players == 0) {
            actions.push(html! {
                <button type="button" class="btn btn-secondary cl-small" data-testid="cm-close" disabled={self.busy}
                    onclick={ask(format!("Close the table of {}?", name), "Nobody is seated. The table closes and the game is finished; it cannot be opened again.".to_string(), "Close table", Action::Close { id: game.id.clone() })}>
                    {"Close table"}<span class="sr-only">{format!(" of {}", name)}</span>
                </button>
            });
        }
        if game.can_move(now) {
            let id = game.id.clone();
            actions.push(html! {
                <button type="button" class="btn btn-secondary cl-small" data-testid="cm-move" disabled={self.busy} onclick={link.callback(move |_| Msg::MoveOpen(id.clone()))}>
                    {"Move"}<span class="sr-only">{format!(" {}", name)}</span>
                </button>
            });
        }
        if game.can_cancel() {
            let (label, title, text, button) = match (kind, game.state.as_str()) {
                (Kind::HomeGame, _) => ("Cancel", format!("Cancel {}?", name), "Only this night is cancelled; other nights of the series stay. Everyone in the group is told. This cannot be undone.", "Cancel this night"),
                (_, "proposed") => ("Withdraw", format!("Withdraw {}?", name), "The challenge is withdrawn for both clubs. This cannot be undone.", "Withdraw challenge"),
                _ => ("Cancel", format!("Cancel {}?", name), "The competition is cancelled for everyone. This cannot be undone.", "Cancel competition"),
            };
            actions.push(html! {
                <button type="button" class="btn btn-secondary cl-small" data-testid="cm-cancel" disabled={self.busy} onclick={ask(title, text.to_string(), button, act(GameAction::Cancel))}>
                    {label}<span class="sr-only">{format!(" {}", name)}</span>
                </button>
            });
        }
        let waiting = (game.state == "scheduled" && game.starts > now).then(|| html! { <span class="sp-sub">{"It can be opened at its start time."}</span> });
        let move_form = self.moving.as_ref().filter(|moving| moving.game == game.id).map(|moving| {
            let onsubmit = link.callback(|event: SubmitEvent| {
                event.prevent_default();
                Msg::SubmitMove
            });
            html! {
                <form class="cm-inline-form" {onsubmit} novalidate=true data-testid="cm-move-form">
                    { field("cm-move-time", "New date and time", "datetime-local", &moving.first_local, self.move_error.clone(), Some("On the clock of the time zone below. Only this night moves."), None,
                        link.callback(|event: InputEvent| Msg::MoveEdit(false, input_value(&event)))) }
                    { field("cm-move-zone", "Time zone", "text", &moving.zone, None, None, Some("cm-zones"),
                        link.callback(|event: InputEvent| Msg::MoveEdit(true, input_value(&event)))) }
                    <div class="cl-row-actions">
                        <button type="submit" class="btn btn-primary cl-small" disabled={self.busy}>{"Move this night"}</button>
                        <button type="button" class="btn btn-secondary cl-small" onclick={link.callback(|_| Msg::MoveClose)}>{"Keep the time"}</button>
                    </div>
                </form>
            }
        });
        html! {
            <li key={game.id.clone()} class="cl-row cm-game" data-state={game.state.clone()} data-testid="cm-game">
                <span class="cl-row-name">{&settings.name}</span>
                <span class="cl-row-meta">
                    <span class={classes!("cm-state", state_class)} data-testid="cm-state">{state_text}</span>
                    <span class="sp-sub">{who}</span>
                    if let Some(role) = role.filter(|role| *role == Role::Viewer) {
                        <span class="cl-role">{role.label()}</span>
                    }
                </span>
                <span class="cl-row-text" data-testid="cm-when">{game.when_words(&self.zone)}</span>
                <span class="cl-row-text">{rules}</span>
                if let Some(live) = live {
                    <span class="cl-row-text" data-testid="cm-live">{live}</span>
                }
                { for standings }
                if !actions.is_empty() || waiting.is_some() {
                    <span class="cl-row-actions">{ for actions }{ for waiting }</span>
                }
                { for move_form }
            </li>
        }
    }

    fn groups(&self, ctx: &Context<Self>, dashboard: &Dashboard) -> Html {
        let link = ctx.link();
        let mine = dashboard.my_groups();
        let owned = dashboard.owned(&self.me);
        let at_limit = owned >= community::OWNED_MAX;
        let onsubmit = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            Msg::SubmitGroup
        });
        html! {
            <>
                <section class="cl-card" aria-labelledby="cm-groups-title">
                    <h2 id="cm-groups-title">{"Your groups"}</h2>
                    if mine.is_empty() {
                        <p class="sp-sub" data-testid="cm-groups-empty">{"You are not in a group yet. Create one and invite friends, or accept an invitation."}</p>
                    } else {
                        <ul class="cl-list" data-testid="cm-groups">
                            { for mine.iter().map(|group| self.group_row(ctx, group)) }
                        </ul>
                    }
                </section>
                <datalist id="cm-zones">
                    { for self.zones.iter().map(|zone| html! { <option value={zone.clone()} /> }) }
                </datalist>
                <section class="cl-card" aria-labelledby="cm-create-title">
                    <h2 id="cm-create-title">{"Create a group"}</h2>
                    if at_limit {
                        <p class="sp-sub" data-testid="cm-group-limit">{format!("You own {} groups, which is the most one player can own. Archive one to create another.", community::OWNED_MAX)}</p>
                    } else {
                        <form class="sp-form" {onsubmit} novalidate=true>
                            { field("cm-group-name", "Group name", "text", &self.group_name, self.group_error.clone(), Some("3 to 50 characters. You then invite accepted friends to play or to watch."), None,
                                link.callback(|event: InputEvent| Msg::GroupName(input_value(&event)))) }
                            <button type="submit" class="btn btn-primary" id="cm-group-create" disabled={self.busy}>{"Create group"}</button>
                        </form>
                    }
                </section>
            </>
        }
    }

    fn group_row(&self, ctx: &Context<Self>, group: &Group) -> Html {
        let link = ctx.link();
        let open = self.open_group.as_deref() == Some(group.id.as_str());
        let id = group.id.clone();
        html! {
            <li key={group.id.clone()} class="cl-row cm-group" data-testid="cm-group">
                <span class="cl-row-name">{&group.name}</span>
                <span class="cl-row-meta">
                    <span class={classes!("cl-role", group.role.wire())}>{group.role.label()}</span>
                    if group.role != Role::Owner {
                        <span class="sp-sub">{format!("Owner: {}", group.owner_name)}</span>
                    }
                </span>
                <span class="cl-row-actions">
                    <button type="button" class="btn btn-secondary cl-small" data-testid="cm-group-toggle" aria-expanded={open.to_string()}
                        onclick={link.callback(move |_| Msg::ToggleGroup(id.clone()))}>
                        { if open { "Close" } else if group.role == Role::Owner { "Manage" } else { "Members" } }
                        <span class="sr-only">{format!(" {}", group.name)}</span>
                    </button>
                </span>
                if open {
                    { self.group_panel(ctx, group) }
                }
            </li>
        }
    }

    fn group_panel(&self, ctx: &Context<Self>, group: &Group) -> Html {
        let link = ctx.link();
        let roster = match &self.roster {
            None => return html! { <p class="sp-sub" role="status">{"Loading the members…"}</p> },
            Some(Err(error)) => return html! { <p class="form-status failure" role="alert">{format!("Could not load the members: {}", error)}</p> },
            Some(Ok(roster)) => roster,
        };
        let owner = group.role == Role::Owner;
        let ask = |title: String, text: String, button: &'static str, action: Action| {
            link.callback(move |_: MouseEvent| Msg::Ask(Confirm { title: title.clone(), text: text.clone(), button, action: action.clone() }))
        };
        let members = html! {
            <ul class="cm-members" data-testid="cm-members">
                { for roster.members.iter().map(|member| {
                    let revoke = (owner && member.player_id != self.me).then(|| member.ticket.clone()).flatten().map(|ticket| {
                        let pending = member.accepted.is_none();
                        let action = Action::UseTicket { group: group.id.clone(), name: group.name.clone(), action: TicketAction::Revoke, ticket, who: Some(member.username.clone()) };
                        let (title, text, button) = if pending {
                            (format!("Withdraw the invitation to {}?", member.username), "They can no longer accept it.".to_string(), "Withdraw invitation")
                        } else {
                            (format!("Remove {} from {}?", member.username, group.name), "They lose access to the group's games at once. At an open table, their cards are folded when it is safe and their chips are returned to them.".to_string(), "Remove")
                        };
                        html! {
                            <button type="button" class="btn btn-secondary cl-small" data-testid="cm-revoke" disabled={self.busy} onclick={ask(title, text, button, action)}>
                                { if pending { "Withdraw" } else { "Remove" } }<span class="sr-only">{format!(" {}", member.username)}</span>
                            </button>
                        }
                    });
                    html! {
                        <li key={member.player_id.clone()}>
                            <span class="cm-member-name">{&member.username}</span>
                            <span class={classes!("cl-role", member.role.wire())}>{member.role.label()}</span>
                            if member.accepted.is_none() {
                                <span class="cl-status">{"Invited"}</span>
                            }
                            { for revoke }
                        </li>
                    }
                }) }
            </ul>
        };
        let invite = owner.then(|| self.invite_form(ctx, roster));
        let night = owner.then(|| match &self.night {
            Some((id, draft)) if id == &group.id => self.night_form(ctx, draft),
            _ => {
                let id = group.id.clone();
                html! {
                    <button type="button" class="btn btn-primary cl-small" data-testid="cm-night-new" onclick={link.callback(move |_| Msg::NightOpen(id.clone()))}>
                        {"New home game"}
                    </button>
                }
            }
        });
        let ending = if owner {
            html! {
                <button type="button" class="btn btn-danger cl-small" data-testid="cm-archive" disabled={self.busy}
                    onclick={ask(format!("Archive {}?", group.name), "The group is closed for everyone and its scheduled games are cancelled. Open games must be closed first. This cannot be undone.".to_string(), "Archive group", Action::Archive { group: group.id.clone(), name: group.name.clone() })}>
                    {"Archive group"}
                </button>
            }
        } else {
            match group.ticket.clone() {
                Some(ticket) => html! {
                    <button type="button" class="btn btn-secondary cl-small" data-testid="cm-leave" disabled={self.busy}
                        onclick={ask(format!("Leave {}?", group.name), "You lose access to the group's games at once. To come back, the owner has to invite you again.".to_string(), "Leave group",
                            Action::UseTicket { group: group.id.clone(), name: group.name.clone(), action: TicketAction::Leave, ticket, who: None })}>
                        {"Leave group"}
                    </button>
                },
                None => html! {},
            }
        };
        html! {
            <div class="cm-panel" data-testid="cm-panel">
                <h3>{format!("Members ({} of {})", roster.size(), community::GROUP_MAX)}</h3>
                {members}
                if !owner && group.role == Role::Viewer {
                    <p class="sp-sub">{"You are a viewer here: you can watch the group's games but cannot take a seat."}</p>
                }
                { for invite }
                { for night }
                <div class="cl-row-actions cm-ending">{ending}</div>
            </div>
        }
    }

    fn invite_form(&self, ctx: &Context<Self>, roster: &Roster) -> Html {
        let link = ctx.link();
        let body = match &self.friends {
            None => html! { <p class="sp-sub" role="status">{"Loading your friends…"}</p> },
            Some(Err(error)) => html! { <p class="form-status failure" role="alert">{format!("Could not load your friends: {}", error)}</p> },
            Some(Ok(friends)) => {
                let free: Vec<&Friend> = friends.iter().filter(|friend| !roster.members.iter().any(|member| member.player_id == friend.user_id)).collect();
                let room = community::GROUP_MAX.saturating_sub(roster.size());
                let too_many = self.picked.len() > community::INVITE_MAX.min(room);
                if free.is_empty() {
                    html! { <p class="sp-sub" data-testid="cm-invite-none">{"All your accepted friends are already in this group or invited. Add friends from a player's profile first."}</p> }
                } else if room == 0 {
                    html! { <p class="sp-sub">{"The group is full."}</p> }
                } else {
                    let count = self.picked.len();
                    let label = match (count, self.invite_role) {
                        (0, _) => "Choose friends to invite".to_string(),
                        (1, Role::Viewer) => "Invite 1 friend to watch".to_string(),
                        (1, _) => "Invite 1 friend to play".to_string(),
                        (count, Role::Viewer) => format!("Invite {} friends to watch", count),
                        (count, _) => format!("Invite {} friends to play", count),
                    };
                    html! {
                        <>
                            <fieldset class="cm-friends" data-testid="cm-friends">
                                <legend>{"Friends"}</legend>
                                { for free.iter().map(|friend| {
                                    let id = friend.user_id.clone();
                                    let checked = self.picked.contains(&friend.user_id);
                                    html! {
                                        <label key={friend.user_id.clone()} class="cm-friend">
                                            <input type="checkbox" {checked} onchange={link.callback(move |_| Msg::Pick(id.clone()))} />
                                            <span>{&friend.username}</span>
                                        </label>
                                    }
                                }) }
                            </fieldset>
                            <div class="lobby-field">
                                <label for="cm-invite-role">{"Invite them as"}</label>
                                <select id="cm-invite-role" class="lobby-input" onchange={link.callback(|event: Event| Msg::InviteRole(select_value(&event)))}>
                                    <option value="player" selected={self.invite_role == Role::Player}>{"Players (can sit down)"}</option>
                                    <option value="viewer" selected={self.invite_role == Role::Viewer}>{"Viewers (watch only)"}</option>
                                </select>
                                <p class="lobby-hint">{"One invitation has one role. If one person does not qualify, nobody in the batch is invited."}</p>
                            </div>
                            if too_many {
                                <p class="lobby-field-error" role="alert">{format!("Choose at most {} at a time.", community::INVITE_MAX.min(room))}</p>
                            }
                            <button type="button" class="btn btn-primary cl-small" data-testid="cm-invite-send" disabled={self.busy || count == 0 || too_many}
                                onclick={link.callback(|_| Msg::SubmitInvite)}>{label}</button>
                        </>
                    }
                }
            }
        };
        html! {
            <div class="cm-invite">
                <h3>{"Invite friends"}</h3>
                {body}
            </div>
        }
    }

    fn night_form(&self, ctx: &Context<Self>, draft: &NightDraft) -> Html {
        let link = ctx.link();
        let problems = self.night_problems();
        let error = |name: &str| self.night_error(name, &problems);
        let edit = |apply: fn(&mut NightDraft, String)| link.callback(move |event: InputEvent| Msg::NightEdit(apply, input_value(&event)));
        let choose = |apply: fn(&mut NightDraft, String)| link.callback(move |event: Event| Msg::NightEdit(apply, select_value(&event)));
        let onsubmit = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            Msg::SubmitNight
        });
        let nights = draft.scheduled.then(|| draft.nights()).flatten();
        let zone = draft.time_zone.trim();
        let preview = draft.scheduled.then(|| {
            let first = LocalTime::parse(&draft.first_local)?;
            let count = nights?;
            (count > 0).then(|| match count {
                1 => format!("1 night: {} ({}).", first.words(), zone),
                count => format!("{} nights, the first on {} ({}).", count, first.words(), zone),
            })
        }).flatten();
        html! {
            <form class="sp-form cm-night-form" {onsubmit} novalidate=true data-testid="cm-night-form">
                <h3>{"New home game"}</h3>
                <p class="sp-sub">{"A private cash table for this group. Creating it seats nobody and moves no chips; players buy in on the table page."}</p>
                { field("cm-night-name", "Name", "text", &draft.name, error("name"), Some("3 to 50 characters."), None, edit(|draft, value| draft.name = value)) }
                <div class="cm-form-grid">
                    <div class="lobby-field">
                        <label for="cm-night-game">{"Game"}</label>
                        <select id="cm-night-game" class="lobby-input" onchange={choose(|draft, value| draft.game_type = value)}>
                            <option value="texas_holdem" selected={draft.game_type == "texas_holdem"}>{"Texas Hold'em"}</option>
                            <option value="omaha" selected={draft.game_type == "omaha"}>{"Omaha"}</option>
                        </select>
                    </div>
                    <div class="lobby-field">
                        <label for="cm-night-betting">{"Betting"}</label>
                        <select id="cm-night-betting" class="lobby-input" onchange={choose(|draft, value| draft.betting_structure = value)}>
                            <option value="no_limit" selected={draft.betting_structure == "no_limit"}>{"No-limit"}</option>
                            <option value="pot_limit" selected={draft.betting_structure == "pot_limit"}>{"Pot-limit"}</option>
                        </select>
                    </div>
                    { field("cm-night-seats", "Seats", "number", &draft.max_players, error("maxPlayers"), Some("2 to 10."), None, edit(|draft, value| draft.max_players = value)) }
                    { field("cm-night-blind", "Big blind (chips)", "number", &draft.big_blind, error("bigBlind"), Some("2 or more; the small blind is half."), None, edit(|draft, value| draft.big_blind = value)) }
                    { field("cm-night-min", "Smallest buy-in (chips)", "number", &draft.min_buy_in, error("minBuyIn"), Some("10 to 50,000."), None, edit(|draft, value| draft.min_buy_in = value)) }
                    { field("cm-night-max", "Largest buy-in (chips)", "number", &draft.max_buy_in, error("maxBuyIn"), Some("10 to 50,000."), None, edit(|draft, value| draft.max_buy_in = value)) }
                    { field("cm-night-clock", "Seconds to act", "number", &draft.time_bank, error("timeBank"), Some("5 to 120."), None, edit(|draft, value| draft.time_bank = value)) }
                </div>
                <fieldset class="cm-when">
                    <legend>{"When"}</legend>
                    <label class="cm-friend">
                        <input type="radio" name="cm-night-when" checked={!draft.scheduled} onchange={link.callback(|_| Msg::NightEdit(|draft, _| draft.scheduled = false, String::new()))} />
                        <span>{"Now: one game that can be opened right away"}</span>
                    </label>
                    <label class="cm-friend">
                        <input type="radio" name="cm-night-when" id="cm-night-series" checked={draft.scheduled} onchange={link.callback(|_| Msg::NightEdit(|draft, _| draft.scheduled = true, String::new()))} />
                        <span>{"A schedule: up to 12 nights"}</span>
                    </label>
                </fieldset>
                if draft.scheduled {
                    <div class="cm-form-grid">
                        <div class="lobby-field">
                            <label for="cm-night-frequency">{"Repeats"}</label>
                            <select id="cm-night-frequency" class="lobby-input" onchange={choose(|draft, value| draft.frequency = value)}>
                                <option value="weekly" selected={draft.frequency == "weekly"}>{"Every week"}</option>
                                <option value="biweekly" selected={draft.frequency == "biweekly"}>{"Every two weeks"}</option>
                                <option value="monthly" selected={draft.frequency == "monthly"}>{"Every month"}</option>
                            </select>
                        </div>
                        { field("cm-night-zone", "Time zone", "text", &draft.time_zone, error("timeZone"), Some("The clock the games follow, for example America/New_York."), Some("cm-zones"), edit(|draft, value| draft.time_zone = value)) }
                        { field("cm-night-first", "First night", "datetime-local", &draft.first_local, error("firstLocal"), Some("Date and time on that time zone's clock."), None, edit(|draft, value| draft.first_local = value)) }
                        { field("cm-night-last", "Last date", "date", &draft.ends_on, error("endsOn"), Some("Included. For a single night, use the date of the first night."), None, edit(|draft, value| draft.ends_on = value)) }
                    </div>
                    if let Some(preview) = preview {
                        <p class="sp-sub" data-testid="cm-night-preview">{preview}</p>
                    }
                    <p class="lobby-hint cm-dst">{DST_NOTE}</p>
                }
                <div class="cl-row-actions">
                    <button type="submit" class="btn btn-primary" id="cm-night-create" disabled={self.busy}>
                        { match (draft.scheduled, nights) {
                            (false, _) => "Create home game".to_string(),
                            (true, Some(count)) if count > 1 => format!("Schedule {} nights", count),
                            (true, _) => "Schedule".to_string(),
                        } }
                    </button>
                    <button type="button" class="btn btn-secondary" onclick={link.callback(|_| Msg::NightClose)}>{"Cancel"}</button>
                </div>
            </form>
        }
    }

    fn propose_section(&self, ctx: &Context<Self>, club: &ClubScope) -> Html {
        let link = ctx.link();
        if !club.can_manage {
            return html! {};
        }
        let id_note = html! {
            <p class="sp-sub cm-club-id">
                {"This club's ID, for a manager of another club who wants to challenge you: "}
                <code data-testid="cm-club-id">{&club.id}</code>
                {". It is not the join code and lets nobody join."}
            </p>
        };
        if !self.proposing {
            return html! {
                <div class="cm-propose">
                    <button type="button" class="btn btn-primary cl-small" data-testid="cm-propose-open" onclick={link.callback(|_| Msg::ProposeToggle)}>{"Propose a competition"}</button>
                    {id_note}
                </div>
            };
        }
        let draft = &self.proposal;
        let problems = self.propose_problems();
        let error = |name: &str| self.propose_error(name, &problems);
        let edit = |apply: fn(&mut TemplateDraft, String)| link.callback(move |event: InputEvent| Msg::ProposeEdit(apply, input_value(&event)));
        let choose = |apply: fn(&mut TemplateDraft, String)| link.callback(move |event: Event| Msg::ProposeEdit(apply, select_value(&event)));
        let onsubmit = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            Msg::SubmitPropose
        });
        html! {
            <form class="sp-form cm-propose" {onsubmit} novalidate=true data-testid="cm-propose-form">
                <h3>{"Propose a competition"}</h3>
                <p class="sp-sub">{"A private tournament for club members. Proposing it moves no chips: each player pays the buy-in when they register on the tournament page."}</p>
                <fieldset class="cm-when">
                    <legend>{"Who plays"}</legend>
                    <label class="cm-friend">
                        <input type="radio" name="cm-propose-who" checked={!self.versus} onchange={link.callback(|_| Msg::ProposeVersus(false))} />
                        <span>{format!("Members of {}", club.name)}</span>
                    </label>
                    <label class="cm-friend">
                        <input type="radio" name="cm-propose-who" id="cm-propose-versus" checked={self.versus} onchange={link.callback(|_| Msg::ProposeVersus(true))} />
                        <span>{format!("{} against another club", club.name)}</span>
                    </label>
                </fieldset>
                if self.versus {
                    { field("cm-propose-opponent", "The other club's ID", "text", &self.opponent, error("opponentId"),
                        Some("Ask one of their managers for the club ID shown in the Competitions section of their club page. Never ask for, or enter, a join code. Their owner or a manager has to approve the challenge; each club gets half the places."), None,
                        link.callback(|event: InputEvent| Msg::ProposeOpponent(input_value(&event)))) }
                }
                { field("cm-propose-name", "Name", "text", &draft.name, error("name"), Some("Up to 50 characters."), None, edit(|draft, value| draft.name = value)) }
                <div class="cm-form-grid">
                    <div class="lobby-field">
                        <label for="cm-propose-game">{"Game"}</label>
                        <select id="cm-propose-game" class="lobby-input" onchange={choose(|draft, value| draft.game_type = value)}>
                            <option value="texas_holdem" selected={draft.game_type == "texas_holdem"}>{"Texas Hold'em"}</option>
                            <option value="omaha" selected={draft.game_type == "omaha"}>{"Omaha"}</option>
                        </select>
                    </div>
                    <div class="lobby-field">
                        <label for="cm-propose-betting">{"Betting"}</label>
                        <select id="cm-propose-betting" class="lobby-input" onchange={choose(|draft, value| draft.betting_structure = value)}>
                            <option value="no_limit" selected={draft.betting_structure == "no_limit"}>{"No-limit"}</option>
                            <option value="pot_limit" selected={draft.betting_structure == "pot_limit"}>{"Pot-limit"}</option>
                        </select>
                    </div>
                    { field("cm-propose-buyin", "Buy-in (chips)", "number", &draft.buy_in, error("buyIn"), Some("10 to 50,000, paid by each player at registration."), None, edit(|draft, value| draft.buy_in = value)) }
                    { field("cm-propose-max", "Largest field", "number", &draft.max_players, error("maxPlayers"), Some(if self.versus { "2 to 36, an even number." } else { "2 to 36." }), None, edit(|draft, value| draft.max_players = value)) }
                    { field("cm-propose-seats", "Seats per table", "number", &draft.seats_per_table, error("seatsPerTable"), Some("3 to 9; at most 4 tables."), None, edit(|draft, value| draft.seats_per_table = value)) }
                    { field("cm-propose-min", "Players needed to start", "number", &draft.min_players, error("minPlayers"), Some("2 or more."), None, edit(|draft, value| draft.min_players = value)) }
                    { field("cm-propose-prizes", "Prizes (%)", "text", &draft.prizes, error("prizePercentages"), Some("Largest first, totalling 100, for example 60, 30, 10."), None, edit(|draft, value| draft.prizes = value)) }
                    { field("cm-propose-blind", "First big blind (chips)", "number", &draft.big_blind, error("bigBlind"), Some("2 or more."), None, edit(|draft, value| draft.big_blind = value)) }
                    { field("cm-propose-level", "Hands per blind level", "number", &draft.hands_per_level, error("handsPerLevel"), Some("1 to 100."), None, edit(|draft, value| draft.hands_per_level = value)) }
                    { field("cm-propose-clock", "Seconds to act", "number", &draft.time_bank, error("timeBank"), Some("5 to 120."), None, edit(|draft, value| draft.time_bank = value)) }
                </div>
                <div class="cl-row-actions">
                    <button type="submit" class="btn btn-primary" id="cm-propose-send" disabled={self.busy}>
                        { if self.versus { "Send challenge" } else { "Create competition" } }
                    </button>
                    <button type="button" class="btn btn-secondary" onclick={link.callback(|_| Msg::ProposeToggle)}>{"Cancel"}</button>
                </div>
                {id_note}
            </form>
        }
    }
}

#[derive(Properties, PartialEq)]
struct ConfirmProps {
    title: String,
    text: String,
    button: &'static str,
    cancel: Callback<MouseEvent>,
    go: Callback<MouseEvent>,
}

#[function_component(ConfirmDialog)]
fn confirm_dialog(props: &ConfirmProps) -> Html {
    // Keyboard focus starts on the safe choice.
    use_effect_with((), |_| crate::components::auth::focus_by_id("cm-confirm-cancel"));
    let on_key = {
        let cancel = props.cancel.clone();
        Callback::from(move |event: KeyboardEvent| {
            if event.key() == "Escape" {
                if let Ok(click) = MouseEvent::new("click") {
                    cancel.emit(click);
                }
            }
        })
    };
    html! {
        <div class="cl-backdrop" onkeydown={on_key}>
            <div class="cl-dialog" role="alertdialog" aria-modal="true" aria-labelledby="cm-confirm-title" aria-describedby="cm-confirm-text">
                <h2 id="cm-confirm-title">{&props.title}</h2>
                <p id="cm-confirm-text">{&props.text}</p>
                <div class="cl-row-actions">
                    <button type="button" class="btn btn-secondary" id="cm-confirm-cancel" onclick={props.cancel.clone()}>{"Go back"}</button>
                    <button type="button" class="btn btn-danger" id="cm-confirm-go" onclick={props.go.clone()}>{props.button}</button>
                </div>
            </div>
        </div>
    }
}
