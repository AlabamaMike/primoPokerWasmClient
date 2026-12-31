// Challenges and cosmetic rewards:
//
// * `ChallengesPage` (`/challenges`): daily, weekly and seasonal objectives
//   with progress and countdowns, the star tally and its milestones.
// * `Collection`: every title and frame, which are owned, and the controls
//   to wear one of each. Shown on the profile.
// * `ChallengesTeaser`: a short panel for the Progress page linking here.
//
// What this must never do: offer a claim step (rewards arrive by
// themselves), or present stars as something to spend, buy, transfer or
// gain an advantage with. Stars are a permanent tally of completions.
use std::rc::Rc;

use gloo_events::EventListener;
use gloo_timers::callback::Interval;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;
use yew_router::prelude::Link;

use crate::components::cosmetics::{FramedAvatar, TitleText};
use crate::services::challenge_service::{
    self as challenges, Board, Catalog, Cosmetic, EquipRefusal, Equipped, Objective, Rollover, Slot, CHALLENGES_EVENT,
    PERIODS,
};
use crate::services::support_service::millis_text;
use crate::services::{api, auth_service, notification_service};
use crate::types::{AppRoute, PokerError};
use crate::utils::format;

/// How often the countdowns are brought up to date (milliseconds).
const TICK_MS: u32 = 15_000;

fn words(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => "The server could not be reached.".to_string(),
        PokerError::AuthenticationError(_) => "You are signed out. Sign in again to see your challenges.".to_string(),
        PokerError::GameError(message) | PokerError::WebSocketError(message) | PokerError::Unknown(message) => {
            if api::error_status(error) == Some(503) {
                "Challenges are temporarily unavailable. Nothing is lost; try again in a moment.".to_string()
            } else {
                message.clone()
            }
        }
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    }
}

fn account() -> Option<String> {
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

fn grouped(number: u64) -> String {
    format::chips(number.min(i64::MAX as u64) as i64)
}

fn stars_text(stars: u64) -> String {
    format!("{} {}", grouped(stars), if stars == 1 { "star" } else { "stars" })
}

fn day_text(millis: f64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis as i64)
        .map(|moment| moment.format("%-d %b %Y").to_string())
        .unwrap_or_default()
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Failed(String),
    Ready(Rc<(Catalog, Board)>),
}

async fn read() -> Loaded {
    let catalog = match challenges::catalog().await {
        Ok(catalog) => catalog,
        Err(error) => return Loaded::Failed(words(&error)),
    };
    match challenges::board().await {
        Ok(board) => Loaded::Ready(Rc::new((catalog, board))),
        Err(error) => Loaded::Failed(words(&error)),
    }
}

fn known() -> Loaded {
    match (challenges::known_catalog(), challenges::latest()) {
        (Some(catalog), Some(board)) if !board.first_end().is_some_and(|end| js_sys::Date::now() >= end) => {
            Loaded::Ready(Rc::new((catalog, board)))
        }
        _ => Loaded::Loading,
    }
}

// ---------------------------------------------------------------------------
// A reward
// ---------------------------------------------------------------------------

#[derive(Properties, PartialEq)]
pub struct RewardChipProps {
    /// The cosmetic's id (an objective's or a milestone's `rewardId`).
    pub id: Option<String>,
    /// The catalog to resolve it in.
    pub catalog: Catalog,
    /// Whether the signed-in player owns it; `None` leaves the state out.
    #[prop_or_default]
    pub owned: Option<bool>,
}

/// A reward by name with what it is: a frame shows its ring, a title its
/// text. An id this catalog does not know reads "A new reward".
#[function_component(RewardChip)]
pub fn reward_chip(props: &RewardChipProps) -> Html {
    let cosmetic = props.id.as_deref().and_then(|id| props.catalog.cosmetic(id));
    let state = props.owned.map(|owned| {
        if owned {
            html! { <span class="cz-owned" data-owned="true">{"Owned"}</span> }
        } else {
            html! { <span class="cz-owned locked" data-owned="false">{"Not earned yet"}</span> }
        }
    });
    match cosmetic {
        Some(cosmetic) => html! {
            <span class="cz-reward" data-reward={cosmetic.id.clone()} data-slot={cosmetic.slot.key()}>
                { swatch(cosmetic) }
                <span class="cz-reward-name">{ &cosmetic.name }</span>
                <span class="cz-reward-kind">{ cosmetic.slot.key() }</span>
                { state.unwrap_or_default() }
            </span>
        },
        None => html! {
            <span class="cz-reward unknown">
                <span class="cz-reward-name">{"A new reward"}</span>
                { state.unwrap_or_default() }
            </span>
        },
    }
}

/// A small picture of a cosmetic: the ring of a frame, a tag for a title.
fn swatch(cosmetic: &Cosmetic) -> Html {
    match cosmetic.slot {
        Slot::Frame => match cosmetic.frame_style() {
            Some(style) => html! { <span class="cz-swatch" {style} aria-hidden="true"><span></span></span> },
            None => html! { <span class="cz-swatch plain" aria-hidden="true"><span></span></span> },
        },
        Slot::Title => html! { <span class="cz-swatch-title" aria-hidden="true">{"Aa"}</span> },
    }
}

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

fn bar(label: String, percent: u32, text: String, done: bool) -> Html {
    html! {
        <div
            class={classes!("pg-bar", "cz-bar", done.then_some("done"))}
            role="progressbar"
            aria-label={label}
            aria-valuemin="0"
            aria-valuemax="100"
            aria-valuenow={percent.to_string()}
            aria-valuetext={text}
        >
            <span class="pg-bar-fill" style={format!("width: {}%", percent.min(100))}></span>
        </div>
    }
}

fn objective_card(objective: &Objective, catalog: &Catalog, board: &Board) -> Html {
    let done = objective.is_complete();
    let owned = objective.reward_id.as_deref().map(|id| board.owns(id));
    let (id, starts) = objective.key();
    html! {
        <li
            key={format!("{}@{}", id, starts)}
            class={classes!("cz-objective", done.then_some("done"))}
            data-objective={objective.id.clone()}
            data-starts={starts.to_string()}
            data-done={done.to_string()}
        >
            <div class="cz-objective-head">
                <h3>{ &objective.name }</h3>
                if done {
                    <span class="cz-done-mark"><span aria-hidden="true">{"✓ "}</span>{"Completed"}</span>
                }
            </div>
            <p class="cz-objective-description">{ &objective.description }</p>
            { bar(format!("Progress in {}", objective.name), objective.percent(), objective.count_text(), done) }
            <p class="cz-objective-count">
                <span data-testid="count">{ objective.count_text() }</span>
                if done {
                    <span class="cz-star-earned">
                        <span aria-hidden="true">{" · ★ "}</span><span class="sr-only">{" · "}</span>{"1 star earned"}
                        if let Some(at) = objective.completed_at {
                            { format!(" on {}", format::timestamp(&millis_text(at))) }
                        }
                    </span>
                } else if objective.remaining > 0 {
                    { format!(" · {} to go", grouped(objective.remaining)) }
                }
            </p>
            <p class="cz-objective-reward">
                <span class="cz-reward-label">{ if done { "Reward: " } else { "First completion earns: " } }</span>
                <RewardChip id={objective.reward_id.clone()} catalog={catalog.clone()} {owned} />
            </p>
        </li>
    }
}

fn period_note(period: &str) -> &'static str {
    match period {
        "daily" => "A new set every day at 00:00 UTC.",
        "weekly" => "A new set every Monday at 00:00 UTC.",
        "seasonal" => "A new set each quarter: 1 January, 1 April, 1 July and 1 October at 00:00 UTC.",
        _ => "",
    }
}

fn period_section(period: &str, catalog: &Catalog, board: &Board, now: f64) -> Html {
    let objectives: Vec<&Objective> = board.in_period(period).collect();
    if objectives.is_empty() {
        return html! {};
    }
    let label = challenges::period_label(period);
    let end = objectives.iter().filter_map(|objective| objective.ends_at).fold(None, |least: Option<f64>, end| {
        Some(least.map_or(end, |least| least.min(end)))
    });
    let done = objectives.iter().filter(|objective| objective.is_complete()).count();
    let title_id = format!("cz-period-{}", period);
    html! {
        <section class="pg-card cz-period" aria-labelledby={title_id.clone()} data-period={period.to_string()}>
            <div class="cz-period-head">
                <h2 id={title_id}>{ format!("{} challenges", label) }</h2>
                <span class="cz-period-done">{ format!("{} of {} completed", done, objectives.len()) }</span>
            </div>
            if let Some(end) = end {
                <p class="cz-countdown" data-testid="countdown">
                    if now >= end {
                        {"This period has ended."}
                    } else {
                        {"Ends in "}<strong>{ challenges::countdown_text(end, now) }</strong>
                        if let Some(when) = challenges::end_text(end) {
                            { format!(", on {}", when) }
                        }
                        {". "}
                    }
                    <span class="cz-period-note">{ period_note(period) }</span>
                </p>
            }
            <ul class="cz-objectives">
                { for objectives.iter().map(|objective| objective_card(objective, catalog, board)) }
            </ul>
        </section>
    }
}

fn stars_card(catalog: &Catalog, board: &Board) -> Html {
    html! {
        <section class="pg-card cz-stars" aria-labelledby="cz-stars-title">
            <h2 id="cz-stars-title">{"Stars"}</h2>
            <p class="cz-star-count" data-testid="stars">
                <span class="cz-star" aria-hidden="true">{"★"}</span>
                <strong data-stars={board.stars.to_string()}>{ stars_text(board.stars) }</strong>
            </p>
            <p class="pg-note">
                {"You get one star each time you complete a challenge, also when you already own its reward. Stars are a permanent tally and nothing more: they cannot be spent, bought or given to anyone, and they change nothing about chips, experience, standings or who you are seated with."}
            </p>
            { match &board.next_milestone {
                Some(next) => html! {
                    <div class="cz-next" data-testid="next-milestone">
                        <p class="cz-next-line">
                            {"Next: at "}<strong>{ stars_text(next.stars) }</strong>{" you get "}
                            <RewardChip id={Some(next.reward_id.clone())} catalog={catalog.clone()} />
                        </p>
                        { bar(
                            "Stars toward the next reward".to_string(),
                            board.milestone_percent().unwrap_or(0),
                            format!("{} of {} stars", grouped(board.stars.min(next.stars)), grouped(next.stars)),
                            false,
                        ) }
                        <p class="cz-objective-count">
                            { format!("{} of {} stars", grouped(board.stars.min(next.stars)), grouped(next.stars)) }
                        </p>
                    </div>
                },
                None => html! { <p class="pg-note" data-testid="next-milestone">{"You have every star reward."}</p> },
            } }
            if !catalog.milestones.is_empty() {
                <ul class="cz-milestones" aria-label="Star rewards">
                    { for catalog.milestones.iter().map(|milestone| html! {
                        <li data-milestone={milestone.stars.to_string()}>
                            <span class="cz-milestone-stars">{ stars_text(milestone.stars) }</span>
                            <RewardChip id={Some(milestone.reward_id.clone())} catalog={catalog.clone()} owned={Some(board.owns(&milestone.reward_id))} />
                        </li>
                    }) }
                </ul>
            }
        </section>
    }
}

#[function_component(ChallengesPage)]
pub fn challenges_page() -> Html {
    let loaded = use_state(known);
    let now = use_state(js_sys::Date::now);
    // Set when a reload was spent on an ended window and the server still
    // shows that window (this device's clock is ahead).
    let stuck = use_state(|| false);
    let rollover = use_mut_ref(Rollover::default);
    let owner = use_mut_ref(account);

    let load = {
        let (loaded, now, stuck, rollover) = (loaded.clone(), now.clone(), stuck.clone(), rollover.clone());
        Callback::from(move |show_loading: bool| {
            let (loaded, now, stuck, rollover) = (loaded.clone(), now.clone(), stuck.clone(), rollover.clone());
            if show_loading {
                loaded.set(Loaded::Loading);
            }
            spawn_local(async move {
                let answer = read().await;
                let moment = js_sys::Date::now();
                now.set(moment);
                if let Loaded::Ready(both) = &answer {
                    stuck.set(rollover.borrow().stuck(both.1.first_end(), moment));
                }
                // A failed background re-read keeps what is on screen.
                if matches!(answer, Loaded::Failed(..)) && matches!(*loaded, Loaded::Ready(_)) && !show_loading {
                    return;
                }
                loaded.set(answer);
            });
        })
    };

    {
        let (load, loaded, owner) = (load.clone(), loaded.clone(), owner.clone());
        use_effect_with((), move |_| {
            load.emit(false);
            let window = web_sys::window().expect("window");
            let on_change = {
                let load = load.clone();
                EventListener::new(&window, CHALLENGES_EVENT, move |_| {
                    // Another account (or none): what is on screen is not
                    // theirs. Drop it before anything else.
                    let current = account();
                    let changed = *owner.borrow() != current;
                    if changed {
                        *owner.borrow_mut() = current;
                        loaded.set(Loaded::Loading);
                    }
                    load.emit(false);
                })
            };
            // Back online after the notification socket was down: a notice
            // may have been missed.
            let on_reconnect = EventListener::new(&window, notification_service::RECONNECT_EVENT, |_| challenges::announce_if_older(5_000.0));
            let on_visible = window.document().map(|document| {
                let (load, shown) = (load.clone(), document.clone());
                EventListener::new(&document, "visibilitychange", move |_| {
                    if !shown.hidden() {
                        load.emit(false);
                    }
                })
            });
            move || drop((on_change, on_reconnect, on_visible))
        });
    }

    // Countdowns, and the end of a window: discard and read again, once.
    {
        let (load, loaded, now, rollover) = (load.clone(), loaded.clone(), now.clone(), rollover.clone());
        let first_end = match &*loaded {
            Loaded::Ready(both) => both.1.first_end(),
            _ => None,
        };
        use_effect_with(first_end.map(|end| end as i64), move |_| {
            let tick = Interval::new(TICK_MS.min(first_end.map_or(TICK_MS, |end| {
                // Tick sooner when the end is near, so the page rolls over
                // within a second or two of it.
                ((end - js_sys::Date::now()).clamp(1_000.0, TICK_MS as f64)) as u32
            })), move || {
                let moment = js_sys::Date::now();
                now.set(moment);
                if rollover.borrow_mut().due(first_end, moment) {
                    challenges::rollover();
                    // Showing "loading" ends this effect and drops the
                    // interval; that must not happen inside its own
                    // callback, so it is done a moment later.
                    let (loaded, load) = (loaded.clone(), load.clone());
                    gloo_timers::callback::Timeout::new(0, move || {
                        loaded.set(Loaded::Loading);
                        load.emit(false);
                    })
                    .forget();
                }
            });
            move || drop(tick)
        });
    }

    let on_refresh = {
        let load = load.clone();
        Callback::from(move |_: MouseEvent| {
            // The guard is kept: if the server still shows the ended
            // window, the page waits for the player again.
            challenges::rollover();
            load.emit(true);
        })
    };

    html! {
        <div class="sp-page pg-page cz-page">
            <header class="sp-header">
                <div>
                    <h1>{"Challenges"}</h1>
                    <p class="sp-sub">
                        {"Small goals for each day, week and season. Completing one earns a title or an avatar frame to show on your profile. Rewards arrive by themselves; there is nothing to claim. They are for show only: not chips, and worth nothing in any game."}
                    </p>
                    <p class="pg-note" id="cz-links">
                        {"Choose what to wear on your "}
                        <Link<AppRoute> to={AppRoute::Profile}>{"profile"}</Link<AppRoute>>
                        {". Levels and badges are on "}
                        <Link<AppRoute> to={AppRoute::Progress}>{"Progress"}</Link<AppRoute>>
                        {"."}
                    </p>
                </div>
            </header>
            { match &*loaded {
                Loaded::Loading => html! {
                    <div class="sp-state-box" role="status" id="cz-loading">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Loading your challenges…"}</p>
                    </div>
                },
                Loaded::Failed(message) => html! {
                    <div class="sp-state-box" role="alert" id="cz-failed">
                        <p>{ format!("Your challenges could not be loaded. {}", message) }</p>
                        <button type="button" class="btn btn-secondary" id="cz-retry" onclick={load.reform(|_| true)}>{"Try again"}</button>
                    </div>
                },
                Loaded::Ready(both) => {
                    let (catalog, board) = (&both.0, &both.1);
                    html! {
                        <>
                            if *stuck {
                                <div class="cz-stuck" role="status" id="cz-stuck">
                                    <p>{"A period has ended by this device's clock, but the server has not started the next one yet. Your progress is safe."}</p>
                                    <button type="button" class="btn btn-secondary" onclick={on_refresh.clone()}>{"Refresh"}</button>
                                </div>
                            }
                            { stars_card(catalog, board) }
                            { for PERIODS.iter().map(|period| period_section(period, catalog, board, *now)) }
                            // Periods a newer server may add.
                            { for {
                                let mut extra: Vec<&str> = Vec::new();
                                for objective in &board.objectives {
                                    if !PERIODS.contains(&objective.period.as_str()) && !extra.contains(&objective.period.as_str()) {
                                        extra.push(objective.period.as_str());
                                    }
                                }
                                extra.into_iter().map(|period| period_section(period, catalog, board, *now)).collect::<Vec<_>>()
                            } }
                            <p class="pg-note cz-rules">
                                {"A cash hand counts when it is settled, for every player dealt in; a tournament counts when it finishes, for every entrant. Tournament hands are not cash hands. A day counts as played when you finish a cash hand or a tournament on that UTC date."}
                            </p>
                        </>
                    }
                }
            } }
        </div>
    }
}

// ---------------------------------------------------------------------------
// The panel on the Progress page
// ---------------------------------------------------------------------------

/// A short summary with a link to the challenges page. Renders the link
/// alone until the board is known; never an error.
#[function_component(ChallengesTeaser)]
pub fn challenges_teaser() -> Html {
    let board = use_state(challenges::latest);
    {
        let board = board.clone();
        use_effect_with((), move |_| {
            let load = {
                let board = board.clone();
                move || {
                    let board = board.clone();
                    spawn_local(async move {
                        match challenges::board().await {
                            Ok(read) => board.set(Some(read)),
                            Err(_) if account().is_none() => board.set(None),
                            Err(_) => {}
                        }
                    });
                }
            };
            load();
            let listener = web_sys::window().map(|window| EventListener::new(&window, CHALLENGES_EVENT, move |_| load()));
            move || drop(listener)
        });
    }
    html! {
        <section class="pg-card cz-teaser" aria-labelledby="cz-teaser-title" id="pg-challenges">
            <div class="cz-teaser-text">
                <h2 id="cz-teaser-title">{"Challenges"}</h2>
                <p class="sp-sub">
                    { match &*board {
                        Some(board) => format!(
                            "{} of {} completed in the current periods · {} so far. Completing one earns a title or an avatar frame.",
                            board.completed_count(),
                            board.objectives.len(),
                            stars_text(board.stars)
                        ),
                        None => "Daily, weekly and seasonal goals that earn titles and avatar frames.".to_string(),
                    } }
                </p>
            </div>
            <Link<AppRoute> to={AppRoute::Challenges} classes="btn btn-secondary">{"See challenges"}</Link<AppRoute>>
        </section>
    }
}

// ---------------------------------------------------------------------------
// The collection and what is worn (profile)
// ---------------------------------------------------------------------------

#[derive(Properties, PartialEq)]
pub struct CollectionProps {
    /// The signed-in player's id, picture and initial, for the preview.
    pub player_id: String,
    #[prop_or_default]
    pub url: Option<String>,
    #[prop_or_default]
    pub initial: AttrValue,
    #[prop_or_default]
    pub name: AttrValue,
    /// Changes when the profile was saved or reloaded: read again.
    #[prop_or_default]
    pub refresh: u32,
}

#[derive(Clone, PartialEq)]
enum Wardrobe {
    Loading,
    Failed(String),
    /// The catalog and board, what is worn, and whether the profile is public.
    Ready(Rc<(Catalog, Board)>, Equipped, bool),
}

async fn read_wardrobe() -> Wardrobe {
    let both = match read().await {
        Loaded::Ready(both) => both,
        Loaded::Failed(message) => return Wardrobe::Failed(message),
        Loaded::Loading => return Wardrobe::Loading,
    };
    match challenges::my_outfit().await {
        Ok(outfit) => Wardrobe::Ready(both, outfit.worn, outfit.public),
        Err(error) => Wardrobe::Failed(words(&error)),
    }
}

/// Every title and frame, what is owned, and what is worn.
#[function_component(Collection)]
pub fn collection(props: &CollectionProps) -> Html {
    let state = use_state(|| Wardrobe::Loading);
    // The slot being saved, a message about the last save, and whether it
    // is a refusal.
    let saving = use_state(|| None::<Slot>);
    let message = use_state(|| None::<(String, bool)>);
    // Designs from the rewards store join the choices while they are
    // valid: an expired or returned one drops out, even without a new read.
    let economy = crate::components::store::use_economy();
    let now = crate::components::store::use_now();
    let store_designs: Vec<Cosmetic> = economy.as_ref().map(|account| account.wearable(now)).unwrap_or_default();

    let load = {
        let state = state.clone();
        Callback::from(move |show_loading: bool| {
            let state = state.clone();
            if show_loading {
                state.set(Wardrobe::Loading);
            }
            spawn_local(async move {
                let answer = read_wardrobe().await;
                if matches!(answer, Wardrobe::Failed(_)) && matches!(*state, Wardrobe::Ready(..)) && !show_loading {
                    return;
                }
                state.set(answer);
            });
        })
    };

    {
        let (load, state) = (load.clone(), state.clone());
        let owner = props.player_id.clone();
        use_effect_with((props.player_id.clone(), props.refresh), move |_| {
            load.emit(false);
            let listener = web_sys::window().map(|window| {
                EventListener::new(&window, CHALLENGES_EVENT, move |_| {
                    if account().as_deref() != Some(owner.as_str()) {
                        // Not this player's any more.
                        state.set(Wardrobe::Loading);
                    }
                    load.emit(false);
                })
            });
            move || drop(listener)
        });
    }

    let wear = {
        let (state, saving, message, load) = (state.clone(), saving.clone(), message.clone(), load.clone());
        Callback::from(move |(slot, id): (Slot, Option<String>)| {
            let Wardrobe::Ready(both, worn, public) = (*state).clone() else { return };
            if saving.is_some() {
                return;
            }
            // Both slots are sent: the edited one, and the other as it is.
            let next = worn.with(slot, id.clone());
            let label = id
                .as_deref()
                .and_then(|id| both.0.cosmetic(id).cloned().or_else(|| crate::services::economy_service::store_cosmetic(id)))
                .map(|cosmetic| cosmetic.label());
            let (state, saving, message, load) = (state.clone(), saving.clone(), message.clone(), load.clone());
            saving.set(Some(slot));
            message.set(None);
            spawn_local(async move {
                match challenges::equip(next.title.clone(), next.frame.clone()).await {
                    Ok(stored) => {
                        message.set(Some((
                            match label {
                                Some(label) => format!("You are now wearing the {}.", label),
                                None => format!("Your {} was taken off.", slot.key()),
                            },
                            false,
                        )));
                        state.set(Wardrobe::Ready(both, stored, public));
                    }
                    Err(refusal) => {
                        message.set(Some((refusal.text(), true)));
                        if refusal == EquipRefusal::Locked {
                            // The server's collection is the truth (for a
                            // store design: it expired or was returned).
                            load.emit(false);
                            crate::services::economy_service::refresh();
                        }
                    }
                }
                saving.set(None);
            });
        })
    };

    let body = match &*state {
        Wardrobe::Loading => html! { <p class="profile-muted" role="status">{"Loading your titles and frames…"}</p> },
        Wardrobe::Failed(text) => html! {
            <div class="profile-state" role="alert">
                <p>{ format!("Your titles and frames could not be loaded. {}", text) }</p>
                <button type="button" class="btn btn-secondary" onclick={load.reform(|_| true)}>{"Try again"}</button>
            </div>
        },
        Wardrobe::Ready(both, worn, public) => {
            let (catalog, board) = (&both.0, &both.1);
            let hidden = !*public && !worn.is_empty();
            let busy = saving.is_some();
            let group = |slot: Slot, heading: &'static str, none: &'static str| {
                let current = worn.get(slot).map(str::to_string);
                let items: Vec<&Cosmetic> = catalog.cosmetics.iter().filter(|cosmetic| cosmetic.slot == slot).collect();
                let owned_count = items.iter().filter(|cosmetic| board.owns(&cosmetic.id)).count();
                let heading_id = format!("cz-collection-{}", slot.key());
                // An id worn but unknown to this catalog: say so plainly.
                let from_store: Vec<&Cosmetic> = store_designs.iter().filter(|design| design.slot == slot).collect();
                // A store design that is worn but no longer listed as valid
                // (the profile is read less often than the clock moves).
                let lapsed = current
                    .as_deref()
                    .filter(|id| catalog.cosmetic_in(slot, id).is_none() && !from_store.iter().any(|design| design.id == *id))
                    .and_then(crate::services::economy_service::store_cosmetic)
                    .filter(|design| design.slot == slot);
                let unknown_worn = current.as_deref().is_some_and(|id| {
                    catalog.cosmetic_in(slot, id).is_none() && lapsed.is_none() && !from_store.iter().any(|design| design.id == id)
                });
                html! {
                    <div class="cz-slot" role="group" aria-labelledby={heading_id.clone()} data-slot={slot.key()}>
                        <h3 id={heading_id}>
                            { heading }
                            <span class="cz-slot-count">{ format!(" · {} of {} owned", owned_count, items.len()) }</span>
                        </h3>
                        <ul class="cz-items">
                            <li class={classes!("cz-item", current.is_none().then_some("worn"))} data-cosmetic="none">
                                <span class="cz-item-name">{ none }</span>
                                { if current.is_none() {
                                    html! { <span class="cz-wearing" data-testid="wearing">{"Showing now"}</span> }
                                } else {
                                    let wear = wear.clone();
                                    html! {
                                        <button type="button" class="btn btn-secondary cz-wear" disabled={busy}
                                            aria-label={format!("Take off your {}", slot.key())}
                                            onclick={Callback::from(move |_: MouseEvent| wear.emit((slot, None)))}>
                                            {"Take off"}
                                        </button>
                                    }
                                } }
                            </li>
                            if unknown_worn {
                                <li class="cz-item worn" data-cosmetic="unknown">
                                    <span class="cz-item-name">{ format!("A {} this version of the app does not know", slot.key()) }</span>
                                    <span class="cz-wearing">{"Wearing (shown as none here)"}</span>
                                </li>
                            }
                            { for items.iter().map(|cosmetic| {
                                let owned = board.owned(&cosmetic.id);
                                let wearing = current.as_deref() == Some(cosmetic.id.as_str());
                                html! {
                                    <li key={cosmetic.id.clone()}
                                        class={classes!("cz-item", wearing.then_some("worn"), owned.is_none().then_some("locked"))}
                                        data-cosmetic={cosmetic.id.clone()} data-owned={owned.is_some().to_string()}>
                                        { swatch(cosmetic) }
                                        <span class="cz-item-name">
                                            { &cosmetic.name }
                                            <span class="cz-item-source">
                                                { match owned {
                                                    Some(owned) => match owned.unlocked_at {
                                                        Some(at) => format!("Earned {}", day_text(at)),
                                                        None => "Earned".to_string(),
                                                    },
                                                    None => match catalog.source_of(&cosmetic.id) {
                                                        Some(source) => format!("Not earned yet · from {}", source),
                                                        None => "Not earned yet".to_string(),
                                                    },
                                                } }
                                            </span>
                                        </span>
                                        { if wearing {
                                            html! { <span class="cz-wearing" data-testid="wearing">{"Wearing"}</span> }
                                        } else if owned.is_some() {
                                            let (wear, id) = (wear.clone(), cosmetic.id.clone());
                                            html! {
                                                <button type="button" class="btn btn-primary cz-wear" disabled={busy}
                                                    aria-label={format!("Wear the {}", cosmetic.label())}
                                                    onclick={Callback::from(move |_: MouseEvent| wear.emit((slot, Some(id.clone()))))}>
                                                    {"Wear"}
                                                </button>
                                            }
                                        } else {
                                            html! { <span class="cz-locked-word">{"Locked"}</span> }
                                        } }
                                    </li>
                                }
                            }) }
                            { for from_store.iter().map(|design| {
                                let wearing = current.as_deref() == Some(design.id.as_str());
                                html! {
                                    <li key={format!("store-{}", design.id)} class={classes!("cz-item", "cz-store-item", wearing.then_some("worn"))}
                                        data-cosmetic={design.id.clone()} data-owned="true" data-source="store">
                                        { swatch(design) }
                                        <span class="cz-item-name">
                                            { &design.name }
                                            <span class="cz-item-source">
                                                { if crate::services::economy_service::is_premium_style(&design.id) {
                                                    match economy.as_ref().and_then(|account| account.premium_until) {
                                                        Some(until) => format!("Membership design · until {}", day_text(until)),
                                                        None => "Membership design".to_string(),
                                                    }
                                                } else {
                                                    "From the rewards store".to_string()
                                                } }
                                            </span>
                                        </span>
                                        { if wearing {
                                            html! { <span class="cz-wearing" data-testid="wearing">{"Wearing"}</span> }
                                        } else {
                                            let (wear, id) = (wear.clone(), design.id.clone());
                                            html! {
                                                <button type="button" class="btn btn-primary cz-wear" disabled={busy}
                                                    aria-label={format!("Wear the {}", design.label())}
                                                    onclick={Callback::from(move |_: MouseEvent| wear.emit((slot, Some(id.clone()))))}>
                                                    {"Wear"}
                                                </button>
                                            }
                                        } }
                                    </li>
                                }
                            }) }
                            if let Some(design) = &lapsed {
                                <li class="cz-item worn cz-store-item" data-cosmetic={design.id.clone()} data-owned="false" data-source="store">
                                    { swatch(design) }
                                    <span class="cz-item-name">
                                        { &design.name }
                                        <span class="cz-item-source">{"From the rewards store · no longer yours to wear (expired or returned). Other players no longer see it."}</span>
                                    </span>
                                    <span class="cz-wearing">{"Chosen, not shown"}</span>
                                </li>
                            }
                        </ul>
                    </div>
                }
            };
            html! {
                <>
                    <div class="cz-preview" data-testid="cosmetic-preview">
                        <FramedAvatar frame={worn.frame.clone()} url={props.url.clone()} initial={props.initial.clone()} class="cz-preview-avatar" />
                        <div class="cz-preview-text">
                            <strong>{ props.name.clone() }</strong>
                            <TitleText title={worn.title.clone()} />
                            <span class="profile-muted">
                                { if worn.is_empty() {
                                    "You are wearing no title and no frame."
                                } else if hidden {
                                    "This is what you have chosen to wear."
                                } else {
                                    "This is how other players see you where titles and frames are shown."
                                } }
                            </span>
                        </div>
                    </div>
                    if hidden {
                        <p class="cz-hidden-note" role="note" data-testid="cosmetic-hidden">
                            {"Other players cannot see this while your profile is private. To show it, tick \"Let other players view this profile\" under "}
                            <a href="#public-profile-title">{"Public profile"}</a>
                            {" on this page and save."}
                        </p>
                    }
                    <p class="cz-stars-line profile-muted" data-testid="collection-stars">
                        { format!("{} · {} of {} rewards owned. ", stars_text(board.stars), board.inventory.len(), catalog.cosmetics.len()) }
                        <Link<AppRoute> to={AppRoute::Challenges}>{"See challenges"}</Link<AppRoute>>
                    </p>
                    { group(Slot::Title, "Title", "No title") }
                    { group(Slot::Frame, "Avatar frame", "No frame") }
                </>
            }
        }
    };

    html! {
        <section class="profile-card cz-collection" aria-labelledby="cz-collection-title" id="cosmetics">
            <h2 id="cz-collection-title">{"Titles and frames"}</h2>
            <p class="profile-muted">
                {"Earned by completing challenges, or redeemed for reward points in the "}
                <Link<AppRoute> to={AppRoute::Store}>{"rewards store"}</Link<AppRoute>>
                {". Wearing one is optional, and you can wear one title and one frame at a time."}
            </p>
            {body}
            <p class={classes!("cz-message", message.as_ref().is_some_and(|(_, refused)| *refused).then_some("refused"))}
                role="status" aria-live="polite" data-testid="cosmetic-message">
                { message.as_ref().map(|(text, _)| text.clone()).unwrap_or_default() }
            </p>
        </section>
    }
}
