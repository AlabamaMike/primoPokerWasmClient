// /progress: level, experience, lifetime counts, next milestones, the
// badge collection and the showcase. Everything here is cosmetic: never
// chips, value or standing.
use gloo_events::EventListener;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;
use yew_router::prelude::Link;

use super::badge::Medallion;
use super::showcase::Showcase;
use crate::services::notification_service;
use crate::services::progression_service::{
    self as progression, metric_group, metric_label, rarity_label, Achievement, BadgeState, Catalog, Progression,
    GROUPS,
};
use crate::services::support_service::millis_text;
use crate::types::{AppRoute, PokerError};
use crate::utils::format;

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    /// The message, and whether it was the server's "temporarily
    /// unavailable" (503).
    Failed(String, bool),
    Ready(Box<(Catalog, Progression)>),
}

fn words(error: &PokerError) -> String {
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    }
}

async fn read() -> Loaded {
    let catalog = match progression::catalog().await {
        Ok(catalog) => catalog,
        Err(error) => return Loaded::Failed(words(&error), false),
    };
    match progression::my_progression().await {
        Ok(progress) => Loaded::Ready(Box::new((catalog, progress))),
        Err(error) if progression::is_unavailable(&error) => {
            Loaded::Failed("Progress is temporarily unavailable. Nothing is lost; try again in a moment.".to_string(), true)
        }
        Err(error) => Loaded::Failed(words(&error), false),
    }
}

fn grouped(number: u64) -> String {
    format::chips(number.min(i64::MAX as u64) as i64)
}

fn plural(count: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(count), if count == 1 { one } else { many })
}

/// What one counted event is called where the experience rules are listed.
fn rule_label(metric: &str) -> String {
    match metric {
        "cashHands" => "Each cash hand you complete".to_string(),
        "cashWins" => "Winning or sharing a cash pot, on top of the hand".to_string(),
        "tournamentsPlayed" => "Each tournament you finish".to_string(),
        "tournamentsPaid" => "Finishing with a prize, on top of the finish".to_string(),
        "tournamentsWon" => "Winning the tournament, on top of the finish and the prize".to_string(),
        other => format::field_label(other),
    }
}

/// The rules in the order the guide lists them, then any a newer server adds.
fn rules(catalog: &Catalog) -> Vec<(String, u64)> {
    const ORDER: [&str; 5] = ["cashHands", "cashWins", "tournamentsPlayed", "tournamentsPaid", "tournamentsWon"];
    let mut listed: Vec<(String, u64)> =
        ORDER.iter().filter_map(|key| catalog.xp.get(*key).map(|xp| (rule_label(key), *xp))).collect();
    listed.extend(catalog.xp.iter().filter(|(key, _)| !ORDER.contains(&key.as_str())).map(|(key, xp)| (rule_label(key), *xp)));
    listed
}

fn level_card(progress: &Progression, catalog: &Catalog) -> Html {
    let percent = progress.level_percent();
    let (into, size) = progress.level_span();
    let value_text = if progress.has_next_level() {
        format!("{} of {} XP in level {}", grouped(into), grouped(size), progress.level)
    } else {
        format!("Level {}", progress.level)
    };
    html! {
        <section class="pg-card pg-level-card" aria-labelledby="pg-level-title">
            <h2 id="pg-level-title">{"Level"}</h2>
            <p class="pg-level">
                <span class="pg-level-number" id="pg-level">{ format!("Level {}", progress.level) }</span>
                <span class="pg-level-xp" id="pg-xp">{ format!("{} XP in total", grouped(progress.xp)) }</span>
            </p>
            <div
                class="pg-bar pg-bar-level"
                id="pg-level-bar"
                role="progressbar"
                aria-label="Progress through this level"
                aria-valuemin="0"
                aria-valuemax="100"
                aria-valuenow={percent.to_string()}
                aria-valuetext={value_text.clone()}
            >
                <span class="pg-bar-fill" style={format!("width: {}%", percent)}></span>
            </div>
            <p class="pg-level-caption">
                <span id="pg-level-span">{ value_text }</span>
                if progress.has_next_level() {
                    <span id="pg-to-next">{ format!("{} XP to level {}", grouped(progress.xp_to_next_level), progress.level + 1) }</span>
                } else {
                    <span id="pg-to-next">{"The server names no further level."}</span>
                }
            </p>
            <details class="pg-rules">
                <summary>{"How experience is earned"}</summary>
                <ul id="pg-rules">
                    { for rules(catalog).into_iter().map(|(label, xp)| html! { <li>{ format!("{}: {} XP", label, grouped(xp)) }</li> }) }
                </ul>
                if catalog.level_step > 0 {
                    <p class="pg-note">
                        { format!(
                            "Going from one level to the next takes {} XP times the level you are on: {} for level 1, {} for level 2, and so on.",
                            grouped(catalog.level_step), grouped(catalog.level_step), grouped(catalog.level_step * 2)
                        ) }
                    </p>
                }
                <p class="pg-note">{"Experience and badges are for fun. They are not chips, cannot be exchanged for anything and do not affect any game or leaderboard."}</p>
            </details>
        </section>
    }
}

fn totals_card(progress: &Progression) -> Html {
    let totals = &progress.totals;
    let rows: [(&str, &str, u64); 8] = [
        ("cashHands", "Cash hands completed", totals.cash_hands),
        ("cashWins", "Cash pots won or shared", totals.cash_wins),
        ("tournamentsPlayed", "Tournaments finished", totals.tournaments_played),
        ("tournamentsPaid", "Tournament prizes", totals.tournaments_paid),
        ("tournamentsWon", "Tournaments won", totals.tournaments_won),
        ("leagueEvents", "League events finished", totals.league_events),
        ("leagueWins", "League events won", totals.league_wins),
        ("seasonTitles", "League seasons won", totals.season_titles),
    ];
    html! {
        <section class="pg-card" aria-labelledby="pg-totals-title">
            <h2 id="pg-totals-title">{"Lifetime counts"}</h2>
            <p class="sp-sub">{"What your experience and badges are counted from."}</p>
            <dl class="pg-totals" id="pg-totals">
                { for rows.iter().map(|(key, label, count)| html! {
                    <div data-total={*key}>
                        <dt>{ *label }</dt>
                        <dd>{ grouped(*count) }</dd>
                    </div>
                }) }
            </dl>
        </section>
    }
}

/// "3 of 10 cash hands completed"; for the level metric "Level 2 of 5".
fn count_text(badge: &Achievement) -> String {
    if badge.metric == "level" {
        format!("Level {} of {}", grouped(badge.current), grouped(badge.target))
    } else {
        format!("{} of {} {}", grouped(badge.current.min(badge.target)), grouped(badge.target), metric_label(&badge.metric))
    }
}

fn badge_bar(badge: &Achievement) -> Html {
    let percent = badge.percent();
    html! {
        <div
            class="pg-bar"
            role="progressbar"
            aria-label={format!("Progress toward {}", badge.name)}
            aria-valuemin="0"
            aria-valuemax="100"
            aria-valuenow={percent.to_string()}
            aria-valuetext={count_text(badge)}
        >
            <span class="pg-bar-fill" style={format!("width: {}%", percent)}></span>
        </div>
    }
}

fn milestones_card(progress: &Progression) -> Html {
    html! {
        <section class="pg-card" aria-labelledby="pg-milestones-title">
            <h2 id="pg-milestones-title">{"Next milestones"}</h2>
            if progress.milestones.is_empty() {
                <p class="pg-note" id="pg-milestones-none">{"Every milestone is reached."}</p>
            } else {
                <p class="sp-sub">{"The next badge in each line of play."}</p>
                <ul class="pg-milestones" id="pg-milestones">
                    { for progress.milestones.iter().map(|badge| html! {
                        <li key={badge.id.clone()} data-badge={badge.id.clone()}>
                            <div class="pg-milestone-head">
                                <Medallion rarity={badge.rarity.clone()} locked=true />
                                <span class="pg-milestone-name">
                                    <strong>{ &badge.name }</strong>
                                    <span class="pg-rarity-word">{ rarity_label(&badge.rarity) }</span>
                                </span>
                            </div>
                            <p class="pg-badge-description">{ &badge.description }</p>
                            { badge_bar(badge) }
                            <p class="pg-badge-count">
                                { count_text(badge) }
                                if badge.remaining > 0 {
                                    { format!(" ({} to go)", grouped(badge.remaining)) }
                                }
                            </p>
                        </li>
                    }) }
                </ul>
            }
        </section>
    }
}

fn state_line(badge: &Achievement) -> Html {
    match badge.state() {
        BadgeState::Locked => html! {
            <>
                { badge_bar(badge) }
                <p class="pg-badge-count"><span class="pg-state-word">{"Locked"}</span>{ format!(" · {}", count_text(badge)) }</p>
            </>
        },
        BadgeState::Imported => html! {
            <p class="pg-badge-count"><span class="pg-state-word earned">{"Earned"}</span>{" before tracking began"}</p>
        },
        BadgeState::Earned(Some(at)) => html! {
            <p class="pg-badge-count">
                <span class="pg-state-word earned">{"Earned"}</span>
                { format!(" {}", format::timestamp(&millis_text(at))) }
            </p>
        },
        BadgeState::Earned(None) => html! {
            <p class="pg-badge-count"><span class="pg-state-word earned">{"Earned"}</span></p>
        },
    }
}

fn state_key(badge: &Achievement) -> &'static str {
    match badge.state() {
        BadgeState::Locked => "locked",
        BadgeState::Imported => "imported",
        BadgeState::Earned(_) => "earned",
    }
}

fn collection_card(progress: &Progression) -> Html {
    let total = progress.achievements.len() as u64;
    let earned = progress.achievements.iter().filter(|badge| badge.unlocked).count() as u64;
    html! {
        <section class="pg-card pg-collection" aria-labelledby="pg-collection-title">
            <h2 id="pg-collection-title">{"Badges"}</h2>
            <p class="sp-sub" id="pg-earned-count">{ format!("{} of {} earned", grouped(earned), plural(total, "badge", "badges")) }</p>
            { for GROUPS.iter().filter_map(|group| {
                let badges: Vec<&Achievement> =
                    progress.achievements.iter().filter(|badge| metric_group(&badge.metric) == *group).collect();
                if badges.is_empty() {
                    return None;
                }
                let done = badges.iter().filter(|badge| badge.unlocked).count();
                Some(html! {
                    <div class="pg-group" key={*group}>
                        <h3>{ *group }<span class="pg-group-count">{ format!(" {} of {}", done, badges.len()) }</span></h3>
                        if *group == "Club leagues" {
                            <p class="pg-note pg-group-note" id="pg-league-note">
                                {"A league event is a club tournament that belongs to a league season. Finishing one counts here and earns the usual tournament experience. Winning a whole season earns the Season Champion badge and no extra experience."}
                            </p>
                        }
                        <ul class="pg-badges">
                            { for badges.into_iter().map(|badge| html! {
                                <li
                                    key={badge.id.clone()}
                                    class={classes!("pg-badge", format!("pg-badge-{}", state_key(badge)))}
                                    data-badge={badge.id.clone()}
                                    data-state={state_key(badge)}
                                >
                                    <div class="pg-milestone-head">
                                        <Medallion rarity={badge.rarity.clone()} locked={!badge.unlocked} />
                                        <span class="pg-milestone-name">
                                            <strong>{ &badge.name }</strong>
                                            <span class="pg-rarity-word">{ rarity_label(&badge.rarity) }</span>
                                        </span>
                                    </div>
                                    <p class="pg-badge-description">{ &badge.description }</p>
                                    { state_line(badge) }
                                </li>
                            }) }
                        </ul>
                    </div>
                })
            }) }
        </section>
    }
}

#[function_component(ProgressPage)]
pub fn progress_page() -> Html {
    // The kept answer paints at once when both parts are already known.
    let loaded = use_state(|| match (progression::known_catalog(), progression::latest()) {
        (Some(catalog), Some(progress)) => Loaded::Ready(Box::new((catalog, progress))),
        _ => Loaded::Loading,
    });

    let load = {
        let loaded = loaded.clone();
        Callback::from(move |show_loading: bool| {
            let loaded = loaded.clone();
            if show_loading {
                loaded.set(Loaded::Loading);
            }
            spawn_local(async move {
                let answer = read().await;
                // A failed background re-read keeps what is on screen.
                if matches!(answer, Loaded::Failed(..)) && matches!(*loaded, Loaded::Ready(_)) && !show_loading {
                    return;
                }
                loaded.set(answer);
            });
        })
    };

    {
        let load = load.clone();
        use_effect_with((), move |_| {
            load.emit(false);
            let window = web_sys::window().expect("window");
            let on_progress = {
                let load = load.clone();
                EventListener::new(&window, progression::PROGRESS_EVENT, move |_| load.emit(false))
            };
            // Back online after the notification socket was down: a notice
            // may have been missed.
            // (`announce` fires the event the listener above answers.)
            let on_reconnect =
                EventListener::new(&window, notification_service::RECONNECT_EVENT, |_| progression::announce());
            let on_visible = web_sys::window().and_then(|window| window.document()).map(|document| {
                let (load, shown) = (load.clone(), document.clone());
                EventListener::new(&document, "visibilitychange", move |_| {
                    if !shown.hidden() {
                        load.emit(false);
                    }
                })
            });
            move || drop((on_progress, on_reconnect, on_visible))
        });
    }

    html! {
        <div class="sp-page pg-page">
            <header class="sp-header">
                <div>
                    <h1>{"Progress"}</h1>
                    <p class="sp-sub">{"Your level, experience and badges. They are for fun only: not chips, and worth nothing in any game."}</p>
                    <p class="pg-note" id="pg-statistics-link">
                        {"For results and betting habits by position and street, see your "}
                        <Link<AppRoute> to={AppRoute::Statistics}>{"statistics"}</Link<AppRoute>>
                        {"."}
                    </p>
                    // Days played, the streak and the weekly goal, private
                    // to the player: one line that leads to /activity.
                    <p class="pg-note" id="pg-activity">
                        <crate::components::activity::ActivitySummary />
                        {" "}
                        <Link<AppRoute> to={AppRoute::Activity}>{"Activity, weekly goal and recaps"}</Link<AppRoute>>
                        {" · "}
                        <Link<AppRoute> to={AppRoute::Rankings}>{"Rankings"}</Link<AppRoute>>
                    </p>
                </div>
            </header>
            { match &*loaded {
                Loaded::Loading => html! {
                    <div class="sp-state-box" role="status" id="pg-loading">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Loading your progress…"}</p>
                    </div>
                },
                Loaded::Failed(message, unavailable) => html! {
                    <div class="sp-state-box" role="alert" id="pg-failed">
                        <p>{ if *unavailable { message.clone() } else { format!("Your progress could not be loaded: {}", message) } }</p>
                        <button type="button" class="btn btn-secondary" id="pg-retry" onclick={load.reform(|_| true)}>{"Try again"}</button>
                    </div>
                },
                Loaded::Ready(both) => {
                    let (catalog, progress) = (&both.0, &both.1);
                    html! {
                        <>
                            <div class="pg-top">
                                { level_card(progress, catalog) }
                                { totals_card(progress) }
                            </div>
                            <crate::components::challenges::ChallengesTeaser />
                            { milestones_card(progress) }
                            <Showcase />
                            { collection_card(progress) }
                        </>
                    }
                }
            } }
        </div>
    }
}
