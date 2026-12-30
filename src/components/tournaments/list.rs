use gloo_timers::callback::Interval;
use yew::prelude::*;
use yew_router::prelude::*;

use super::create::CreateTournamentModal;
use super::util::{now_ms, payout_summary, start_text, time_ago};
use crate::components::lobby::controls::focused_element;
use crate::components::lobby::lobby_data::{note_rate_limit, polls_paused, rate_limit_pause_text};
use crate::services::auth_service;
use crate::services::tournament_service::{
    self as tournaments, error_text, Tournament, TournamentPage as Page, TournamentStatus,
};
use crate::types::{AppRoute, User};
use crate::utils::format::chips;

/// How often the list reloads while the page is open and visible.
const REFRESH_MS: u32 = 10_000;
const PAGE_SIZE: u32 = 20;
/// The most rows one refresh asks for after "Show more" has been used.
const MAX_ROWS: u32 = tournaments::MAX_PAGE_SIZE;

#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Registering,
    Running,
    Completed,
    All,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Registering, Tab::Running, Tab::Completed, Tab::All];

    fn status(self) -> Option<TournamentStatus> {
        match self {
            Tab::Registering => Some(TournamentStatus::Registering),
            Tab::Running => Some(TournamentStatus::Running),
            Tab::Completed => Some(TournamentStatus::Completed),
            Tab::All => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Registering => "Registering",
            Tab::Running => "Running",
            Tab::Completed => "Completed",
            Tab::All => "All",
        }
    }
}

pub enum Msg {
    SelectTab(Tab),
    Refresh,
    Tick,
    Second,
    /// A page arrived for the tab; `append` when it came from "Show more".
    Loaded(Tab, bool, Result<Page, String>),
    ShowMore,
    ShowCreate,
    HideCreate,
    Created(Tournament),
    Bankroll(Option<(i64, i64)>),
    /// The launch status changed: the create button may switch on or off.
    StatusChanged,
}

pub struct TournamentsPage {
    user: Option<User>,
    /// `(available, reserved)` chips, when the wallet could be read.
    bankroll: Option<(i64, i64)>,
    tab: Tab,
    rows: Vec<Tournament>,
    has_more: bool,
    next_offset: Option<u32>,
    loaded: bool,
    loading: bool,
    error: Option<String>,
    updated: Option<f64>,
    show_create: bool,
    dialog_opener: Option<web_sys::HtmlElement>,
    now: f64,
    _refresh: Interval,
    _clock: Interval,
    _status: Option<gloo_events::EventListener>,
}

impl TournamentsPage {
    fn load(&mut self, ctx: &Context<Self>, append: bool) {
        if self.loading {
            return;
        }
        self.loading = true;
        let tab = self.tab;
        let (limit, offset) = if append {
            (PAGE_SIZE, self.next_offset.unwrap_or(self.rows.len() as u32))
        } else {
            // Keep everything already on screen fresh, not just the first page.
            ((self.rows.len() as u32).clamp(PAGE_SIZE, MAX_ROWS), 0)
        };
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = tournaments::list_tournaments(tab.status(), limit, offset)
                .await
                .map_err(error_text);
            link.send_message(Msg::Loaded(tab, append, result));
        });
    }
}

impl Component for TournamentsPage {
    type Message = Msg;
    type Properties = ();

    fn create(ctx: &Context<Self>) -> Self {
        let refresh = {
            let link = ctx.link().clone();
            Interval::new(REFRESH_MS, move || link.send_message(Msg::Tick))
        };
        let clock = {
            let link = ctx.link().clone();
            Interval::new(1_000, move || link.send_message(Msg::Second))
        };
        let mut page = Self {
            user: auth_service::stored_user(),
            bankroll: None,
            tab: Tab::Registering,
            rows: Vec::new(),
            has_more: false,
            next_offset: None,
            loaded: false,
            loading: false,
            error: None,
            updated: None,
            show_create: false,
            dialog_opener: None,
            now: now_ms(),
            _refresh: refresh,
            _clock: clock,
            _status: crate::components::lobby::lobby_data::on_launch_status(ctx.link().callback(|_| Msg::StatusChanged)),
        };
        page.load(ctx, false);
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            link.send_message(Msg::Bankroll(tournaments::bankroll(false).await));
        });
        page
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::SelectTab(tab) => {
                if tab == self.tab {
                    return false;
                }
                self.tab = tab;
                self.rows.clear();
                self.loaded = false;
                self.has_more = false;
                self.next_offset = None;
                self.error = None;
                // An answer for the previous tab may still be on its way.
                self.loading = false;
                self.load(ctx, false);
                true
            }
            Msg::Refresh => {
                self.load(ctx, false);
                true
            }
            Msg::Tick => {
                // No requests from a background tab or behind the dialog.
                // ...nor while the server has asked for a pause (429).
                if !polls_paused() && !self.show_create {
                    self.load(ctx, false);
                }
                false
            }
            Msg::StatusChanged => true,
            Msg::Second => {
                self.now = now_ms();
                self.user = auth_service::stored_user();
                // Only countdowns change from second to second.
                // Only countdowns change from second to second (a rate-limit
                // pause counts down too).
                !self.show_create
                    && (self.error.is_some()
                        || self.rows.iter().any(|row| row.starts_at.is_some_and(|at| at > self.now)))
            }
            Msg::Loaded(tab, append, result) => {
                if tab != self.tab {
                    return false;
                }
                self.loading = false;
                self.loaded = true;
                match result {
                    Ok(page) => {
                        self.error = None;
                        self.updated = Some(now_ms());
                        self.has_more = page.has_more;
                        self.next_offset = page.next_offset;
                        if append {
                            for row in page.tournaments {
                                if !self.rows.iter().any(|known| known.id == row.id) {
                                    self.rows.push(row);
                                }
                            }
                        } else {
                            self.rows = page.tournaments;
                        }
                    }
                    Err(error) => {
                        note_rate_limit(&error);
                        self.error = Some(error);
                    }
                }
                true
            }
            Msg::ShowMore => {
                self.load(ctx, true);
                true
            }
            Msg::ShowCreate => {
                self.dialog_opener = focused_element();
                self.show_create = true;
                true
            }
            Msg::HideCreate => {
                self.show_create = false;
                if let Some(opener) = self.dialog_opener.take() {
                    let _ = opener.focus();
                }
                true
            }
            Msg::Bankroll(bankroll) => {
                self.bankroll = bankroll;
                true
            }
            Msg::Created(tournament) => {
                self.show_create = false;
                // Registering as the creator reserved the buy-in.
                auth_service::forget_wallet();
                wasm_bindgen_futures::spawn_local(async {
                    let _ = auth_service::refresh_stored_user().await;
                });
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Tournament { id: tournament.id });
                }
                false
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let my_id = self.user.as_ref().map(|user| user.id.to_string()).unwrap_or_default();
        let bankroll = self.bankroll.map(|(available, _)| available);
        let show_create = link.callback(|_: MouseEvent| Msg::ShowCreate);
        let create_blocked = crate::components::lobby::lobby_data::tournaments_blocked();

        let empty_text = match self.tab {
            Tab::Registering => ("No tournaments are open for registration", "Create one and other players will see it here."),
            Tab::Running => ("No tournaments are being played right now", "Tournaments appear here from their first hand to their last."),
            Tab::Completed => ("No tournaments have finished yet", "Final standings are kept here once a tournament is over."),
            Tab::All => ("There are no tournaments yet", "Create the first one."),
        };

        html! {
            <div class="lobby-page tournaments-page">
                <header class="lobby-header">
                    <div class="lobby-user-text">
                        <h2 class="lobby-welcome">{"Tournaments"}</h2>
                        <p class="lobby-bankroll">
                            { match bankroll {
                                Some(bankroll) => html! {
                                    <>
                                        <span class="lobby-bankroll-value">{chips(bankroll)}</span>
                                        {" chips available"}
                                        if let Some((_, reserved)) = self.bankroll.filter(|(_, reserved)| *reserved > 0) {
                                            {format!(" · {} reserved for entries and table stacks", chips(reserved))}
                                        }
                                    </>
                                },
                                None => html! { {"One buy-in each; the last players standing share the prize pool."} },
                            } }
                        </p>
                    </div>
                    <div class="lobby-header-actions">
                        <Link<AppRoute> to={AppRoute::Lobby} classes="lobby-btn ghost">{"Cash tables"}</Link<AppRoute>>
                        <button type="button" class="lobby-btn primary create-tournament-btn" onclick={show_create.clone()}
                            disabled={create_blocked.is_some()} title={create_blocked}>
                            {"Create tournament"}
                        </button>
                    </div>
                </header>

                <section class="tournament-list-panel" aria-label="Tournament list">
                    <div class="tournament-list-head">
                        <div class="tournament-tabs" role="tablist" aria-label="Tournament status">
                            { for Tab::ALL.iter().map(|tab| {
                                let tab = *tab;
                                let active = tab == self.tab;
                                html! {
                                    <button type="button" role="tab" aria-selected={active.to_string()} aria-controls="tournament-list"
                                        class={classes!("tournament-tab", active.then_some("active"))}
                                        onclick={link.callback(move |_: MouseEvent| Msg::SelectTab(tab))}>
                                        {tab.label()}
                                    </button>
                                }
                            }) }
                        </div>
                        <div class="rooms-header-tools">
                            <span class="rooms-updated">
                                { if self.loading { "Updating…".to_string() } else {
                                    self.updated.map(|at| format!("Updated {}", time_ago(at, self.now))).unwrap_or_default()
                                } }
                            </span>
                            <button type="button" class="lobby-btn ghost small tournament-refresh" disabled={self.loading}
                                onclick={link.callback(|_: MouseEvent| Msg::Refresh)}>
                                {"Refresh"}
                            </button>
                        </div>
                    </div>

                    if let Some(error) = &self.error {
                        <div class="lobby-notice error inline" role="alert">
                            <span class="lobby-notice-text">
                                <strong>{"Could not load tournaments. "}</strong>
                                { match rate_limit_pause_text() {
                                    Some(pause) => format!("Too many requests. {}", pause),
                                    None => error.clone(),
                                } }
                                if !self.rows.is_empty() { {" Showing the last list that loaded."} }
                            </span>
                            <button type="button" class="lobby-btn ghost small" disabled={self.loading}
                                onclick={link.callback(|_: MouseEvent| Msg::Refresh)}>{"Retry now"}</button>
                        </div>
                    }

                    <div id="tournament-list" role="tabpanel" aria-label={self.tab.label()}>
                        if !self.loaded {
                            <p class="tournament-list-state" role="status" aria-busy="true">{"Loading tournaments…"}</p>
                        } else if self.rows.is_empty() {
                            if self.error.is_none() {
                                <div class="rooms-empty">
                                    <h4>{empty_text.0}</h4>
                                    <p>{empty_text.1}</p>
                                    <button type="button" class="lobby-btn primary" onclick={show_create}>{"Create a tournament"}</button>
                                </div>
                            }
                        } else {
                            <ul class="tournament-list">
                                { for self.rows.iter().map(|row| html! {
                                    <TournamentRow key={row.id.clone()} tournament={row.clone()} my_id={my_id.clone()} now={self.now}
                                        show_status={self.tab == Tab::All} />
                                }) }
                            </ul>
                            if self.has_more {
                                <div class="tournament-more">
                                    <button type="button" class="lobby-btn secondary" disabled={self.loading}
                                        onclick={link.callback(|_: MouseEvent| Msg::ShowMore)}>
                                        { if self.loading { "Loading…" } else { "Show more" } }
                                    </button>
                                </div>
                            }
                        }
                    </div>
                </section>

                if self.show_create {
                    <CreateTournamentModal
                        {bankroll}
                        on_close={link.callback(|_| Msg::HideCreate)}
                        on_created={link.callback(Msg::Created)}
                    />
                }
            </div>
        }
    }
}

#[derive(Properties, PartialEq)]
struct RowProps {
    tournament: Tournament,
    my_id: String,
    now: f64,
    /// Show the status badge (the "All" tab mixes states).
    show_status: bool,
}

#[function_component(TournamentRow)]
fn tournament_row(props: &RowProps) -> Html {
    let t = &props.tournament;
    let mine = t.is_entrant(&props.my_id);
    let hosting = t.is_creator(&props.my_id);
    let status_class = match t.status {
        TournamentStatus::Registering => "registering",
        TournamentStatus::Running | TournamentStatus::Settling => "running",
        TournamentStatus::Completed => "completed",
        _ => "cancelled",
    };
    let when = match t.status {
        TournamentStatus::Registering => ("Start", start_text(t, props.now)),
        TournamentStatus::Running | TournamentStatus::Settling => (
            "Progress",
            format!("Level {} · {} of {} left", t.level.max(1), t.players_left(), t.entrants.len()),
        ),
        TournamentStatus::Completed => (
            "Finished",
            t.finished_at.map(|at| time_ago(at, props.now)).unwrap_or_else(|| "Finished".to_string()),
        ),
        _ => ("Cancelled", "Entries were refunded".to_string()),
    };
    let pool = if t.status == TournamentStatus::Registering && t.prize_pool == 0 {
        format!("{} if full", chips(t.buy_in * t.max_players as i64))
    } else {
        chips(t.prize_pool)
    };

    html! {
        <li class={classes!("tournament-row", status_class, mine.then_some("mine"))}>
            <Link<AppRoute> to={AppRoute::Tournament { id: t.id.clone() }} classes="tournament-row-link">
                <div class="tournament-row-main">
                    <span class="tournament-row-name">{&t.name}</span>
                    if t.club_id.is_some() {
                        <span class="tournament-badge club">{"Club event · members only"}</span>
                    }
                    <span class="tournament-row-game">{format!("{} · {} · {}", t.game_name(), t.betting_name(), payout_summary(t))}</span>
                    if let Some(host) = t.creator_username.as_deref().filter(|name| !hosting && !name.is_empty()) {
                        <span class="tournament-row-host">{format!("Hosted by {}", host)}</span>
                    }
                    <span class="tournament-badges">
                        if props.show_status || t.status == TournamentStatus::Settling {
                            <span class={classes!("tournament-badge", status_class)}>{t.status.label()}</span>
                        }
                        if mine { <span class="tournament-badge mine">{"Registered"}</span> }
                        if hosting { <span class="tournament-badge host">{"Yours"}</span> }
                        if t.status == TournamentStatus::Registering {
                            if t.paused { <span class="tournament-badge paused">{"Registration paused"}</span> }
                            if t.is_full() { <span class="tournament-badge full">{"Full"}</span> }
                            if t.waitlisted > 0 { <span class="tournament-badge">{format!("{} waiting", t.waitlisted)}</span> }
                        }
                    </span>
                </div>
                <dl class="tournament-row-facts">
                    <div><dt>{"Buy-in (chips)"}</dt><dd>{chips(t.buy_in)}</dd></div>
                    <div><dt>{"Entrants"}</dt><dd>{format!("{}/{}", t.registered, t.max_players)}</dd></div>
                    <div><dt>{"Prize pool (chips)"}</dt><dd>{pool}</dd></div>
                    <div class="when"><dt>{when.0}</dt><dd>{when.1}</dd></div>
                </dl>
                <span class="tournament-row-open" aria-hidden="true">{"›"}</span>
            </Link<AppRoute>>
        </li>
    }
}
