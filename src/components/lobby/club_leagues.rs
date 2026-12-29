// A club's leagues, for the club page: the seasons, one season's schedule,
// scoring, calendar and standings, and for the club's owner and managers the
// templates, a new season and the season controls.
//
// The component does its own reads (`league_service`). Who may manage is the
// server's `canManage` on each answer, never the role this page was given.
// Every date shown is an instant from the server's calendar, written in the
// season's own time zone and, when that differs, in the viewer's. League
// points are a score, never chips: only the `prize` and `prizes` columns are
// chips (tournament winnings, already paid to the wallet).
use gloo_timers::callback::Interval;
use yew::prelude::*;
use yew_router::prelude::*;

use super::league_forms::{SeasonForm, TemplateForm};
use super::lobby_data::format_chips;
use crate::services::league_service::{
    self as leagues, CalendarEvent, Failure, Season, SeasonAction, SeasonPage, Standing, Template, TemplateList,
};
use crate::services::notification_service::CLUB_EVENT;
use crate::types::AppRoute;

/// The open season is read again this often while it is active or paused.
const REFRESH_SECONDS: u32 = 30;

#[derive(Properties, PartialEq)]
pub struct ClubLeaguesProps {
    pub club_id: String,
    pub club_name: String,
    /// The signed-in player is a manager or the owner of the club (a hint
    /// only: the controls follow the server's `canManage`).
    pub can_host: bool,
    /// A league change may have opened or closed a club game: read the club lobby again.
    pub on_changed: Callback<()>,
}

#[derive(Clone, PartialEq)]
pub enum Panel {
    None,
    Templates,
    NewTemplate,
    NewSeason,
}

pub enum Msg {
    Reload,
    Page(usize, Result<SeasonPage, Failure>),
    Templates(Result<TemplateList, Failure>),
    Open(String),
    Back,
    Season(String, Result<Season, Failure>),
    TogglePast,
    More,
    Show(Panel),
    TemplateDone(Option<Template>),
    SeasonDone(Option<Season>),
    Ask(SeasonAction),
    Keep,
    Do(SeasonAction),
    Done(SeasonAction, Result<Season, Failure>),
    ClubChanged(Option<String>),
    Tick,
    Dismiss,
}

pub struct ClubLeagues {
    seasons: Vec<Season>,
    seasons_loaded: bool,
    has_more: bool,
    loading_more: bool,
    list_error: Option<String>,
    /// From the latest answer of the server.
    can_manage: bool,
    templates: Vec<Template>,
    templates_loaded: bool,
    /// The season being looked at.
    open: Option<String>,
    season: Option<Season>,
    season_error: Option<String>,
    show_past: bool,
    panel: Panel,
    confirming: Option<SeasonAction>,
    busy: Option<SeasonAction>,
    /// (is an error, text)
    notice: Option<(bool, String)>,
    my_id: String,
    viewer_zone: String,
    _club_listener: Option<gloo_events::EventListener>,
    _refresh: Interval,
}

/// `?season=<id>` of the page's address: a link from a league game's
/// tournament page or from a notification opens that season.
fn season_in_address() -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    search
        .trim_start_matches('?')
        .split('&')
        .find_map(|pair| pair.strip_prefix("season="))
        .map(str::to_string)
        .filter(|id| !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

impl ClubLeagues {
    fn load_page(&self, ctx: &Context<Self>, offset: usize) {
        let (club, link) = (ctx.props().club_id.clone(), ctx.link().clone());
        wasm_bindgen_futures::spawn_local(async move {
            let answer = leagues::seasons(&club, offset).await.map_err(|error| leagues::failure(&error, None));
            link.send_message(Msg::Page(offset, answer));
        });
    }

    fn load_templates(&self, ctx: &Context<Self>) {
        let (club, link) = (ctx.props().club_id.clone(), ctx.link().clone());
        wasm_bindgen_futures::spawn_local(async move {
            let answer = leagues::templates(&club).await.map_err(|error| leagues::failure(&error, None));
            link.send_message(Msg::Templates(answer));
        });
    }

    fn load_season(&self, ctx: &Context<Self>) {
        let Some(id) = self.open.clone() else {
            return;
        };
        let (club, link) = (ctx.props().club_id.clone(), ctx.link().clone());
        wasm_bindgen_futures::spawn_local(async move {
            let answer = leagues::season(&club, &id).await.map_err(|error| leagues::failure(&error, None));
            link.send_message(Msg::Season(id, answer));
        });
    }

    fn reload(&self, ctx: &Context<Self>) {
        self.load_page(ctx, 0);
        self.load_templates(ctx);
        self.load_season(ctx);
    }

    /// The fresh copy of a season replaces its row in the list.
    fn remember(&mut self, season: &Season) {
        match self.seasons.iter_mut().find(|known| known.id == season.id) {
            Some(known) => *known = season.clone(),
            None => self.seasons.insert(0, season.clone()),
        }
    }

    fn template(&self, id: &str) -> Option<&Template> {
        self.templates.iter().find(|template| template.id == id)
    }

    /// "Fri 5 Mar 2027, 19:30" in the season's zone, and the same instant in
    /// the viewer's zone when that is a different one.
    fn when(&self, ms: Option<f64>, zone: &str) -> (String, Option<String>) {
        let Some(ms) = ms else {
            return ("Time not given".to_string(), None);
        };
        let yours = leagues::zone_time(ms, &self.viewer_zone).map(|time| time.words());
        match leagues::zone_time(ms, zone) {
            Some(there) if zone == self.viewer_zone => (there.words(), None),
            Some(there) => (there.words(), yours),
            // The browser does not know the season's zone: the viewer's time only, said so.
            None => (yours.unwrap_or_else(|| "Time not readable".to_string()), None),
        }
    }
}

impl Component for ClubLeagues {
    type Message = Msg;
    type Properties = ClubLeaguesProps;

    fn create(ctx: &Context<Self>) -> Self {
        let link = ctx.link().clone();
        let tick = ctx.link().callback(|_| Msg::Tick);
        let leagues = Self {
            seasons: Vec::new(),
            seasons_loaded: false,
            has_more: false,
            loading_more: false,
            list_error: None,
            can_manage: false,
            templates: Vec::new(),
            templates_loaded: false,
            open: season_in_address(),
            season: None,
            season_error: None,
            show_past: false,
            panel: Panel::None,
            confirming: None,
            busy: None,
            notice: None,
            my_id: crate::services::auth_service::stored_user().map(|user| user.id.to_string()).unwrap_or_default(),
            viewer_zone: leagues::browser_zone(),
            _club_listener: web_sys::window().map(|window| {
                gloo_events::EventListener::new(&window, CLUB_EVENT, move |event| {
                    let club = js_sys::Reflect::get(event, &"detail".into())
                        .ok()
                        .and_then(|detail| js_sys::Reflect::get(&detail, &"clubId".into()).ok())
                        .and_then(|club| club.as_string());
                    link.send_message(Msg::ClubChanged(club));
                })
            }),
            _refresh: Interval::new(REFRESH_SECONDS * 1000, move || tick.emit(())),
        };
        leagues.reload(ctx);
        leagues
    }

    fn changed(&mut self, ctx: &Context<Self>, old: &Self::Properties) -> bool {
        if old.club_id != ctx.props().club_id {
            self.seasons.clear();
            self.seasons_loaded = false;
            self.templates.clear();
            self.templates_loaded = false;
            self.open = None;
            self.season = None;
            self.panel = Panel::None;
            self.confirming = None;
            self.notice = None;
            self.can_manage = false;
            self.reload(ctx);
        } else if old.can_host != ctx.props().can_host {
            // The player's role changed: ask the server what they may do now.
            self.panel = Panel::None;
            self.confirming = None;
            self.reload(ctx);
        }
        true
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::Reload => {
                self.list_error = None;
                self.season_error = None;
                self.reload(ctx);
                true
            }
            Msg::Page(offset, Ok(page)) => {
                self.can_manage = page.can_manage;
                self.has_more = page.has_more;
                self.loading_more = false;
                self.list_error = None;
                if offset == 0 {
                    // Keep what was loaded beyond the first page.
                    let older: Vec<Season> = self
                        .seasons
                        .drain(..)
                        .skip(leagues::PAGE_SIZE)
                        .filter(|season| !page.seasons.iter().any(|fresh| fresh.id == season.id))
                        .collect();
                    if !older.is_empty() {
                        self.has_more = true;
                    }
                    self.seasons = page.seasons;
                    self.seasons.extend(older);
                } else {
                    for season in page.seasons {
                        if !self.seasons.iter().any(|known| known.id == season.id) {
                            self.seasons.push(season);
                        }
                    }
                }
                self.seasons_loaded = true;
                if !self.can_manage {
                    self.panel = Panel::None;
                    self.confirming = None;
                }
                true
            }
            Msg::Page(_, Err(failure)) => {
                self.loading_more = false;
                self.list_error = Some(failure.text);
                true
            }
            Msg::Templates(Ok(list)) => {
                self.templates = list.templates;
                self.templates_loaded = true;
                true
            }
            Msg::Templates(Err(_)) => false,
            Msg::Open(id) => {
                if self.open.as_deref() != Some(id.as_str()) {
                    self.season = None;
                }
                self.open = Some(id);
                self.season_error = None;
                self.confirming = None;
                self.panel = Panel::None;
                self.load_season(ctx);
                true
            }
            Msg::Back => {
                self.open = None;
                self.season = None;
                self.season_error = None;
                self.confirming = None;
                self.load_page(ctx, 0);
                true
            }
            Msg::Season(id, answer) => {
                if self.open.as_deref() != Some(id.as_str()) {
                    return false;
                }
                match answer {
                    Ok(season) => {
                        self.remember(&season);
                        if !season.can_manage {
                            self.confirming = None;
                        }
                        self.season = Some(season);
                        self.season_error = None;
                    }
                    // A refresh that fails keeps what is on screen.
                    Err(failure) if self.season.is_some() && !failure.is_stale() => {}
                    Err(failure) => {
                        self.season = None;
                        self.season_error = Some(failure.text);
                    }
                }
                true
            }
            Msg::TogglePast => {
                self.show_past = !self.show_past;
                true
            }
            Msg::More => {
                self.loading_more = true;
                self.load_page(ctx, self.seasons.len().div_ceil(leagues::PAGE_SIZE) * leagues::PAGE_SIZE);
                true
            }
            Msg::Show(panel) => {
                if panel != Panel::None {
                    self.load_templates(ctx);
                }
                self.panel = panel;
                self.notice = None;
                true
            }
            Msg::TemplateDone(created) => {
                if let Some(template) = created {
                    self.notice = Some((false, format!("Template \"{}\" is saved. It can now be used for a season.", template.name)));
                    if !self.templates.iter().any(|known| known.id == template.id) {
                        self.templates.insert(0, template);
                    }
                    self.load_templates(ctx);
                }
                self.panel = Panel::Templates;
                true
            }
            Msg::SeasonDone(created) => {
                self.panel = Panel::None;
                if let Some(season) = created {
                    let opened = season.events.iter().filter(|event| event.tournament().is_some()).count();
                    self.notice = Some((
                        false,
                        format!(
                            "Season \"{}\" of {} is created with {} game{}. {}",
                            season.name,
                            season.league,
                            season.events.len(),
                            if season.events.len() == 1 { "" } else { "s" },
                            match opened {
                                0 => "The server opens each one for registration up to 7 days before it starts.".to_string(),
                                1 => "The first is open for registration now.".to_string(),
                                n => format!("{} are open for registration now.", n),
                            }
                        ),
                    ));
                    self.open = Some(season.id.clone());
                    self.remember(&season);
                    self.season_error = None;
                    // From a lookup after a lost answer it has no calendar: read it.
                    let partial = season.events.is_empty();
                    self.season = Some(season);
                    if partial {
                        self.load_season(ctx);
                    }
                    self.load_page(ctx, 0);
                    ctx.props().on_changed.emit(());
                }
                true
            }
            Msg::Ask(action) => {
                self.confirming = Some(action);
                self.notice = None;
                true
            }
            Msg::Keep => {
                self.confirming = None;
                true
            }
            Msg::Do(action) => {
                let Some(id) = self.open.clone() else {
                    return false;
                };
                if self.busy.is_some() {
                    return false;
                }
                self.busy = Some(action);
                self.confirming = None;
                self.notice = None;
                let (club, link) = (ctx.props().club_id.clone(), ctx.link().clone());
                wasm_bindgen_futures::spawn_local(async move {
                    let answer = leagues::act(&club, &id, action).await.map_err(|error| leagues::failure(&error, Some(action)));
                    link.send_message(Msg::Done(action, answer));
                });
                true
            }
            Msg::Done(action, Ok(season)) => {
                self.busy = None;
                let mut text = action.done_text().to_string();
                if action == SeasonAction::Finalize {
                    text.push_str(&match &season.champion {
                        Some(champion) => format!(" Champion: {} with {}.", champion.name(), points_text(champion.points)),
                        None => " Nobody scored, so the season has no champion.".to_string(),
                    });
                }
                self.notice = Some((false, text));
                if self.open.as_deref() == Some(season.id.as_str()) {
                    self.remember(&season);
                    self.season = Some(season);
                }
                self.load_page(ctx, 0);
                // Syncing, resuming and finalizing can open or cancel club games.
                ctx.props().on_changed.emit(());
                true
            }
            Msg::Done(_, Err(failure)) => {
                self.busy = None;
                // Never offer the same press again on stale state: read first.
                if failure.is_stale() || failure.no_answer {
                    self.reload(ctx);
                }
                self.notice = Some((
                    true,
                    if failure.no_answer {
                        format!("{} The season is being read again: check its state before trying once more.", failure.text)
                    } else {
                        failure.text
                    },
                ));
                true
            }
            Msg::ClubChanged(club) => {
                if club.as_deref().map_or(true, |club| club == ctx.props().club_id) {
                    self.reload(ctx);
                }
                false
            }
            Msg::Tick => {
                let hidden = web_sys::window().and_then(|window| window.document()).is_some_and(|document| document.hidden());
                if !hidden && self.busy.is_none() && self.season.as_ref().is_some_and(Season::is_open) {
                    self.load_season(ctx);
                }
                false
            }
            Msg::Dismiss => {
                self.notice = None;
                true
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        html! {
            <div class="lobby-page club-host">
                <section class="club-leagues" aria-label="Leagues of this club" data-testid="club-leagues">
                    <header class="club-games-head league-head">
                        <h3>{"Leagues"}</h3>
                        if self.can_manage {
                            <span class="league-head-actions">
                                <button type="button" class="lobby-btn ghost small league-templates-button"
                                    aria-expanded={(self.panel == Panel::Templates || self.panel == Panel::NewTemplate).to_string()}
                                    onclick={link.callback(|_| Msg::Show(Panel::Templates))}>
                                    {format!("Templates ({})", self.templates.len())}
                                </button>
                                <button type="button" class="lobby-btn primary small league-new-season"
                                    onclick={link.callback(|_| Msg::Show(Panel::NewSeason))}>{"New season"}</button>
                            </span>
                        }
                    </header>
                    <p class="club-games-empty league-intro">
                        {"A league is a series of club tournaments on a regular day, scored over a season. League points are a score among members: they are not chips."}
                    </p>
                    if let Some((is_error, text)) = &self.notice {
                        <div class={classes!("lobby-notice", "inline", "league-notice", if *is_error { "error" } else { "success" })}
                            role={if *is_error { "alert" } else { "status" }}>
                            <span>{text}</span>
                            <button type="button" class="lobby-notice-close" aria-label="Dismiss" onclick={link.callback(|_| Msg::Dismiss)}>{"×"}</button>
                        </div>
                    }
                    if self.can_manage {
                        { self.view_panel(ctx) }
                    }
                    { if self.open.is_some() { self.view_season(ctx) } else { self.view_list(ctx) } }
                </section>
            </div>
        }
    }
}

fn points_text(points: i64) -> String {
    format!("{} point{}", leagues::group(points), if points == 1 { "" } else { "s" })
}

impl ClubLeagues {
    fn view_panel(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let club_id = ctx.props().club_id.clone();
        match self.panel {
            Panel::None => html! {},
            Panel::Templates => html! {
                <div class="league-panel league-templates" role="region" aria-label="Tournament templates">
                    <header class="club-games-head">
                        <h4>{format!("Tournament templates ({} of {})", self.templates.len(), leagues::MAX_TEMPLATES)}</h4>
                        <span class="league-head-actions">
                            <button type="button" class="lobby-btn secondary small league-new-template"
                                disabled={self.templates.len() >= leagues::MAX_TEMPLATES}
                                onclick={link.callback(|_| Msg::Show(Panel::NewTemplate))}>{"New template"}</button>
                            <button type="button" class="lobby-btn ghost small league-close-panel" onclick={link.callback(|_| Msg::Show(Panel::None))}>{"Close"}</button>
                        </span>
                    </header>
                    <p class="lobby-hint">{"The settings every game of a season uses. Templates cannot be edited or deleted; save a new one under another name for different settings."}</p>
                    if !self.templates_loaded {
                        <p class="club-games-empty" role="status">{"Loading templates…"}</p>
                    } else if self.templates.is_empty() {
                        <p class="club-games-empty">{"No template yet. Save one, then create a season with it."}</p>
                    } else {
                        <ul class="club-game-list league-template-list">
                            { for self.templates.iter().map(|template| html! {
                                <li class="club-game league-template" key={template.id.clone()}>
                                    <div class="club-game-main">
                                        <span class="club-game-name">{&template.name}</span>
                                        <span class="club-game-line">{template.game_words()}</span>
                                    </div>
                                    <dl class="club-game-facts">
                                        <div><dt>{"Buy-in (chips)"}</dt><dd>{format_chips(template.buy_in)}</dd></div>
                                        <div><dt>{"Field"}</dt><dd>{format!("{}–{}, {} a table", template.min_players, template.max_players, template.seats_per_table)}</dd></div>
                                        <div><dt>{"Prizes"}</dt><dd>{template.prize_words()}</dd></div>
                                        <div><dt>{"Blinds"}</dt><dd>{format!("from {}, up every {} hands", template.big_blind, template.hands_per_level)}</dd></div>
                                        <div><dt>{"Clock"}</dt><dd>{format!("{} s", template.time_bank)}</dd></div>
                                    </dl>
                                </li>
                            }) }
                        </ul>
                    }
                </div>
            },
            Panel::NewTemplate => html! {
                <div class="league-panel">
                    <TemplateForm club_id={club_id} taken={self.templates.iter().map(|template| template.name.clone()).collect::<Vec<_>>()}
                        on_done={link.callback(Msg::TemplateDone)} on_stale={link.callback(|_| Msg::Reload)} />
                </div>
            },
            Panel::NewSeason if self.templates_loaded && self.templates.is_empty() => html! {
                <div class="league-panel league-needs-template" role="region" aria-label="New season">
                    <p class="club-games-empty">{"A season needs a tournament template for its games, and this club has none yet."}</p>
                    <div class="league-form-actions">
                        <button type="button" class="lobby-btn ghost small" onclick={link.callback(|_| Msg::Show(Panel::None))}>{"Cancel"}</button>
                        <button type="button" class="lobby-btn primary small league-new-template" onclick={link.callback(|_| Msg::Show(Panel::NewTemplate))}>{"New template"}</button>
                    </div>
                </div>
            },
            Panel::NewSeason if !self.templates_loaded => html! {
                <div class="league-panel"><p class="club-games-empty" role="status">{"Loading templates…"}</p></div>
            },
            Panel::NewSeason => html! {
                <div class="league-panel">
                    <SeasonForm club_id={club_id} templates={self.templates.clone()} seasons={self.seasons.clone()}
                        on_done={link.callback(Msg::SeasonDone)} on_stale={link.callback(|_| Msg::Reload)} />
                </div>
            },
        }
    }

    fn season_row(&self, ctx: &Context<Self>, season: &Season) -> Html {
        let id = season.id.clone();
        let (first, _) = self.when(season.starts, &season.schedule.time_zone);
        let line = match (&season.champion, season.is_finalized() || season.is_archived()) {
            (Some(champion), _) => format!("Champion: {} · {}", champion.name(), points_text(champion.points)),
            (None, true) => "No champion: nobody scored".to_string(),
            (None, false) => season.schedule.words(),
        };
        html! {
            <li class={classes!("club-game", "league-season-row", season.status.clone())} key={season.id.clone()}>
                <div class="club-game-main">
                    <span class="club-game-name">{format!("{} · {}", season.league, season.name)}</span>
                    <span class="club-game-line">{line}</span>
                    <span class="tournament-badges">
                        <span class={classes!("league-badge", season.status.clone())}>{season.status_label()}</span>
                    </span>
                </div>
                <dl class="club-game-facts">
                    <div class="wide"><dt>{"First game"}</dt><dd>{format!("{} ({})", first, season.schedule.time_zone)}</dd></div>
                    <div><dt>{"Rhythm"}</dt><dd>{leagues::frequency_label(&season.schedule.frequency)}</dd></div>
                </dl>
                <div class="club-game-actions">
                    <button type="button" class="lobby-btn secondary small league-open-season"
                        onclick={ctx.link().callback(move |_| Msg::Open(id.clone()))}>{"Open season"}</button>
                </div>
            </li>
        }
    }

    fn view_list(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        if !self.seasons_loaded {
            return match &self.list_error {
                Some(error) => html! {
                    <div class="lobby-notice error inline" role="alert">
                        <span>{format!("The leagues could not be loaded. {}", error)}</span>
                        <button type="button" class="lobby-btn ghost small" onclick={link.callback(|_| Msg::Reload)}>{"Try again"}</button>
                    </div>
                },
                None => html! { <p class="club-games-empty" role="status">{"Loading leagues…"}</p> },
            };
        }
        // Active and paused first, then final ones waiting to be archived.
        let rank = |season: &Season| match season.status.as_str() {
            "active" => 0,
            "paused" => 1,
            _ => 2,
        };
        let mut current: Vec<&Season> = self.seasons.iter().filter(|season| !season.is_archived()).collect();
        current.sort_by_key(|season| rank(season));
        let past: Vec<&Season> = self.seasons.iter().filter(|season| season.is_archived()).collect();
        html! {
            <>
                if current.is_empty() {
                    <p class="club-games-empty league-none">
                        { if self.can_manage { "No season is running. Save a template, then create a season." }
                          else if past.is_empty() && !self.has_more { "This club has no league yet. The owner or a manager can start one." }
                          else { "No season is running right now." } }
                    </p>
                } else {
                    <ul class="club-game-list league-season-list">
                        { for current.iter().map(|season| self.season_row(ctx, season)) }
                    </ul>
                }
                if !past.is_empty() || self.has_more {
                    <div class="league-past">
                        <button type="button" class="lobby-btn ghost small league-toggle-past" aria-expanded={self.show_past.to_string()}
                            onclick={link.callback(|_| Msg::TogglePast)}>
                            { if self.show_past { "Hide past seasons".to_string() }
                              else if self.has_more { format!("Show past seasons ({} or more)", past.len()) }
                              else { format!("Show past seasons ({})", past.len()) } }
                        </button>
                        if self.show_past {
                            if past.is_empty() {
                                <p class="club-games-empty">{"No archived season among those loaded so far."}</p>
                            } else {
                                <ul class="club-game-list league-past-list">
                                    { for past.iter().map(|season| self.season_row(ctx, season)) }
                                </ul>
                            }
                        }
                        if self.has_more {
                            <p class="club-games-foot">
                                {format!("The {} newest seasons are loaded. ", self.seasons.len())}
                                <button type="button" class="lobby-btn ghost small league-more" disabled={self.loading_more}
                                    onclick={link.callback(|_| Msg::More)}>
                                    { if self.loading_more { "Loading…" } else { "Load 50 older seasons" } }
                                </button>
                            </p>
                        }
                    </div>
                }
                if let Some(error) = &self.list_error {
                    <p class="lobby-notice error inline" role="alert">{format!("The list could not be refreshed. {}", error)}</p>
                }
            </>
        }
    }

    fn view_controls(&self, ctx: &Context<Self>, season: &Season) -> Html {
        let link = ctx.link();
        let busy = self.busy.is_some();
        let button = |action: SeasonAction| {
            let (label, class, title) = match action {
                SeasonAction::Sync => ("Check for due games now", "ghost", "Ask the server to open any game that is due, without waiting for its 10-minute round."),
                SeasonAction::Pause => ("Pause season", "ghost", "No new game is opened while paused. Games already open keep their own controls."),
                SeasonAction::Resume => ("Resume season", "secondary", "Games are opened again. Dates that passed while paused are skipped."),
                SeasonAction::Finalize => ("Finalize season…", "ghost", "Freeze the standings and name the champion."),
                SeasonAction::Archive => ("Archive season…", "ghost", "Move the final season to the club's past seasons."),
            };
            let working = self.busy == Some(action);
            let onclick = if action.needs_confirmation() {
                link.callback(move |_| Msg::Ask(action))
            } else {
                link.callback(move |_| Msg::Do(action))
            };
            html! {
                <button type="button" class={classes!("lobby-btn", "small", class, format!("league-{}", action.wire()))}
                    disabled={busy} {title} {onclick} aria-busy={working.to_string()}>
                    { if working { "Working…" } else { label } }
                </button>
            }
        };
        let confirm = match self.confirming {
            Some(SeasonAction::Finalize) => {
                let (open, unopened) = (season.unsettled_games(), season.unopened_games());
                Some((
                    SeasonAction::Finalize,
                    "Finalize this season?",
                    vec![
                        "The standings are frozen as they are now, and the player in first place becomes the season's champion.".to_string(),
                        match unopened {
                            0 => "No dates are waiting to be opened.".to_string(),
                            1 => "The 1 date not yet opened is cancelled and will not be played.".to_string(),
                            n => format!("The {} dates not yet opened are cancelled and will not be played.", n),
                        },
                        match open {
                            0 => "No game is open, so the server should accept this.".to_string(),
                            1 => "1 game is open for registration or in play. The server refuses to finalize until it has finished or been cancelled on its tournament page.".to_string(),
                            n => format!("{} games are open for registration or in play. The server refuses to finalize until each has finished or been cancelled on its tournament page.", n),
                        },
                        "This cannot be undone: a final season stays locked, and its dates stay taken for this league.".to_string(),
                    ],
                    "Finalize season",
                ))
            }
            Some(SeasonAction::Archive) => Some((
                SeasonAction::Archive,
                "Archive this season?",
                vec![
                    "The season moves to the club's past seasons. Members can still read its calendar, results, standings and champion.".to_string(),
                    "This cannot be undone.".to_string(),
                ],
                "Archive season",
            )),
            _ => None,
        };
        html! {
            <div class="league-controls" role="group" aria-label="Season controls for managers">
                <h4>{"Manage"}</h4>
                if season.actions().is_empty() {
                    <p class="lobby-hint">{"This season is archived and read-only."}</p>
                } else {
                    <div class="league-control-buttons">
                        { for season.actions().into_iter().map(button) }
                    </div>
                }
                if season.is_open() {
                    <p class="lobby-hint">
                        {"A game that is already open is managed on its own tournament page (pause, resume, cancel). Pausing the season never removes a seat or moves chips. The schedule, template and scoring of a season cannot be changed."}
                    </p>
                }
                if let Some((action, question, consequences, label)) = confirm {
                    <div class="league-confirm" role="alertdialog" aria-label={question}>
                        <p class="league-confirm-title"><strong>{question}</strong></p>
                        <ul>{ for consequences.iter().map(|line| html! { <li>{line}</li> }) }</ul>
                        <div class="league-form-actions">
                            <button type="button" class="lobby-btn ghost small league-keep" onclick={link.callback(|_| Msg::Keep)}>{"Not now"}</button>
                            <button type="button" class="lobby-btn primary small danger league-confirm-button" disabled={busy}
                                onclick={link.callback(move |_| Msg::Do(action))}>{label}</button>
                        </div>
                    </div>
                }
            </div>
        }
    }

    fn view_event(&self, index: usize, event: &CalendarEvent, zone: &str) -> Html {
        let (class, label, meaning) = event.state();
        let (there, yours) = self.when(event.starts_at, zone);
        let mut results = event.results.clone();
        results.sort_by_key(|result| (result.place, std::cmp::Reverse(result.points)));
        let mine = results.iter().find(|result| !self.my_id.is_empty() && result.player_id == self.my_id);
        html! {
            <li class={classes!("league-event", class)} key={event.event_id.clone()} data-event={event.event_id.clone()}>
                <div class="league-event-head">
                    <span class="league-event-number">{format!("Game {}", index + 1)}</span>
                    <span class={classes!("league-badge", class)} title={meaning}>{label}</span>
                </div>
                <div class="league-event-when">
                    <span class="league-when-there">{format!("{} ", there)}<span class="league-zone">{zone.to_string()}</span></span>
                    if let Some(yours) = yours {
                        <span class="league-when-yours">{format!("{} your time", yours)}</span>
                    }
                </div>
                if !meaning.is_empty() && !matches!(class, "completed" | "running" | "registering") {
                    <p class="league-event-note">{meaning}</p>
                }
                <div class="league-event-foot">
                    if event.tournament().is_some() && class != "completed" {
                        <span class="league-event-registered">{format!("{} registered", event.registered)}</span>
                    }
                    if let Some(result) = mine {
                        <span class="league-event-mine">{format!("You finished {} · {}", leagues::ordinal(result.place.max(1) as usize), points_text(result.points))}</span>
                    }
                    if let Some(id) = event.tournament() {
                        <Link<AppRoute> to={AppRoute::Tournament { id: id.to_string() }} classes="lobby-btn secondary small league-open-game">
                            { match class {
                                "registering" => "Open and register",
                                "running" => "Open game",
                                "completed" => "Tournament page",
                                _ => "Open",
                            } }
                        </Link<AppRoute>>
                    }
                </div>
                if !results.is_empty() {
                    <details class="league-results">
                        <summary>{format!("Results and points ({} players)", results.len())}</summary>
                        <div class="league-table-wrap">
                            <table class="league-table league-result-table">
                                <thead><tr>
                                    <th scope="col">{"Place"}</th><th scope="col">{"Player"}</th>
                                    <th scope="col" class="num" title="Chips won in this tournament">{"Prize (chips)"}</th>
                                    <th scope="col" class="num" title="For playing + place bonus + opponents beaten">{"Points"}</th>
                                </tr></thead>
                                <tbody>
                                    { for results.iter().map(|result| html! {
                                        <tr class={classes!((result.player_id == self.my_id).then_some("me"))}>
                                            <td>{leagues::ordinal(result.place.max(1) as usize)}</td>
                                            <td class="league-player">{result.username.clone().unwrap_or_else(|| "A player".to_string())}</td>
                                            <td class="num">{ if result.prize > 0 { format_chips(result.prize) } else { "–".to_string() } }</td>
                                            <td class="num">
                                                <strong>{leagues::group(result.points)}</strong>
                                                <span class="league-breakdown">{format!(" ({} + {} + {})", result.participation, result.place_points, result.performance)}</span>
                                            </td>
                                        </tr>
                                    }) }
                                </tbody>
                            </table>
                        </div>
                        <p class="lobby-hint">{"Points in brackets: for playing + place bonus + opponents beaten."}</p>
                    </details>
                }
            </li>
        }
    }

    fn view_standings(&self, season: &Season) -> Html {
        let fixed = season.is_finalized() || season.is_archived();
        let row = |standing: &Standing| {
            html! {
                <tr class={classes!((standing.player_id == self.my_id).then_some("me"))}>
                    <td>{standing.rank}</td>
                    <td class="league-player">
                        {standing.name()}
                        if standing.player_id == self.my_id { <span class="league-you">{" (you)"}</span> }
                    </td>
                    <td class="num">{standing.played}</td>
                    <td class="num">{standing.wins}</td>
                    <td class="num"><strong>{leagues::group(standing.points)}</strong></td>
                    <td class="num">{ if standing.prizes > 0 { format_chips(standing.prizes) } else { "–".to_string() } }</td>
                </tr>
            }
        };
        html! {
            <div class="league-block league-standings">
                <h4>{ if fixed { "Final standings" } else { "Standings so far" } }</h4>
                if fixed {
                    <p class={classes!("league-champion", season.champion.is_none().then_some("none"))}>
                        { match &season.champion {
                            Some(champion) => html! { <><strong>{format!("Champion: {}", champion.name())}</strong>{format!(" with {} from {} game{} ({} won).",
                                points_text(champion.points), champion.played, if champion.played == 1 { "" } else { "s" }, champion.wins)}</> },
                            None => html! { {"No champion: nobody scored in this season."} },
                        } }
                    </p>
                }
                if season.standings.is_empty() {
                    <p class="club-games-empty">
                        { if fixed { "No game of this season was completed." } else { "No game has been completed yet. Standings appear after the first finished game." } }
                    </p>
                } else {
                    <div class="league-table-wrap">
                        <table class="league-table league-standings-table">
                            <thead><tr>
                                <th scope="col">{"Rank"}</th><th scope="col">{"Player"}</th>
                                <th scope="col" class="num">{"Played"}</th><th scope="col" class="num">{"Wins"}</th>
                                <th scope="col" class="num">{"Points"}</th>
                                <th scope="col" class="num" title="Chips won in the season's tournaments">{"Prizes (chips)"}</th>
                            </tr></thead>
                            <tbody>{ for season.standings.iter().map(row) }</tbody>
                        </table>
                    </div>
                    <p class="lobby-hint">
                        {"Ranked by points, then wins, then chips won. Points are a league score with no chip value; the prizes column is what each player won in the tournaments themselves."}
                    </p>
                }
            </div>
        }
    }

    fn view_season(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let back = html! {
            <button type="button" class="lobby-btn ghost small league-back" onclick={link.callback(|_| Msg::Back)}>{"← All seasons"}</button>
        };
        let Some(season) = &self.season else {
            return match &self.season_error {
                Some(error) => html! {
                    <div class="league-season">
                        { back }
                        <div class="lobby-notice error inline league-season-error" role="alert"><span>{error}</span></div>
                    </div>
                },
                None => html! { <div class="league-season">{ back }<p class="club-games-empty" role="status">{"Loading season…"}</p></div> },
            };
        };
        let zone = season.schedule.time_zone.clone();
        let same_zone = zone == self.viewer_zone;
        let template = self.template(&season.template_id);
        let (ends, _) = self.when(season.ends, &zone);
        html! {
            <div class={classes!("league-season", season.status.clone())} data-season={season.id.clone()}>
                { back }
                <header class="league-season-head">
                    <h4 class="league-season-title">{format!("{} · {}", season.league, season.name)}</h4>
                    <span class={classes!("league-badge", season.status.clone())}>{season.status_label()}</span>
                </header>
                { match season.status.as_str() {
                    "paused" => html! { <p class="league-state-line">{"Paused: no new game is opened until a manager resumes the season. Games already open carry on."}</p> },
                    "finalized" => html! { <p class="league-state-line">{"Final: the standings are frozen. Dates that had not been opened were cancelled."}</p> },
                    "archived" => html! { <p class="league-state-line">{"Archived: a past season, kept for reading."}</p> },
                    _ => html! {},
                } }
                <div class="league-block league-schedule">
                    <h4>{"Schedule"}</h4>
                    <p class="league-schedule-words">{season.schedule.words()}</p>
                    <p class="lobby-hint league-zone-note">
                        { if same_zone { format!("Times are in {}, which is also your time zone. The season ends {}.", zone, ends) }
                          else { format!("Times are shown in the season's time zone ({}) and in yours ({}). The season ends {} ({}).", zone, self.viewer_zone, ends, zone) } }
                    </p>
                    if let Some(template) = template {
                        <p class="league-template-line">
                            {format!("Every game: {} · {} · buy-in {} chips · {} to {} players · prizes {}",
                                template.name, template.game_words(), format_chips(template.buy_in), template.min_players, template.max_players, template.prize_words())}
                        </p>
                    }
                </div>
                <div class="league-block league-scoring">
                    <h4>{"Scoring"}</h4>
                    <ul class="league-scoring-list">
                        { for season.scoring.words().iter().map(|line| html! { <li>{line}</li> }) }
                    </ul>
                </div>
                if season.can_manage {
                    { self.view_controls(ctx, season) }
                }
                <div class="league-block league-calendar">
                    <h4>{format!("Calendar ({} game{})", season.events.len(), if season.events.len() == 1 { "" } else { "s" })}</h4>
                    if season.events.is_empty() {
                        <p class="club-games-empty">{"The server lists no games for this season."}</p>
                    } else {
                        <ol class="league-event-list">
                            { for season.events.iter().enumerate().map(|(index, event)| self.view_event(index, event, &zone)) }
                        </ol>
                        <p class="lobby-hint">{"Register for a game on its tournament page once it is open; the buy-in comes from your bankroll as for any tournament."}</p>
                    }
                </div>
                { self.view_standings(season) }
            </div>
        }
    }
}
