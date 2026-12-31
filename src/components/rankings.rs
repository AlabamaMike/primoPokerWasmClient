// /rankings: competitive rankings by season. A board of the players who
// chose to share, the signed-in player's own private standing, and the
// choice to share or withdraw (always confirmed, never made for them).
// Rankings change no wallet, stakes, seat, matchmaking, XP, prize or
// cosmetic. Tier names, floors and rule numbers come from the catalog.
use futures::future::join;
use gloo_events::EventListener;
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlSelectElement;
use yew::prelude::*;
use yew_router::prelude::Link;

use crate::services::ranking_service::{
    self as ranking, ordinal, tier_label, Board, Catalog, Ladder, Refusal, Season, Standing, PAGE,
};
use crate::services::auth_service;
use crate::types::AppRoute;

/// Reads asked for by events (a settled hand, the foreground) are at
/// least this far apart; the routes share 30 requests a minute.
const QUIET_MS: f64 = 8_000.0;

/// What is on screen for the chosen season, ladder and page.
#[derive(Clone, PartialEq)]
enum View {
    Loading,
    Ready(Box<(Board, Standing)>),
    Failed(Refusal),
}

/// The sharing question being asked.
#[derive(Clone, Copy, PartialEq)]
enum Asking {
    Share,
    Withdraw,
}

#[derive(Clone, PartialEq)]
enum Change {
    Idle,
    Working,
    Done(&'static str),
    Refused(Refusal),
}

fn utc_date(millis: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .map(|moment| moment.format("%-d %b %Y").to_string())
        .unwrap_or_default()
}

fn utc_minute(millis: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .map(|moment| moment.format("%-d %b %Y, %H:%M UTC").to_string())
        .unwrap_or_default()
}

fn season_dates(season: &Season) -> String {
    // The end is exclusive: the last day is the one before it.
    let mut text = format!("{} to {} (UTC). {}.", utc_date(season.starts_at), utc_date(season.ends_at - 86_400_000), season.state_text());
    if season.scoring_starts_at > season.starts_at {
        text.push_str(&format!(" Results count from {}; earlier play in this quarter was not scored.", utc_minute(season.scoring_starts_at)));
    }
    if !season.is_active() && season.locks_at > season.ends_at {
        text.push_str(&format!(" Scoring closes on {}.", utc_minute(season.locks_at)));
    }
    text
}

fn rules_panel(catalog: &Catalog, ladder: Ladder) -> Html {
    let rules = &catalog.rules;
    let own = rules.ladder(ladder);
    html! {
        <details class="rk-rules" id="rk-rules">
            <summary>{"How ratings and tiers work"}</summary>
            <p>
                { format!("Everyone starts each season at {}. Your rating is {} plus the average of your results, with {} neutral results mixed in so that a few games cannot swing it far. It is a performance score, not a prediction of who beats whom.", rules.baseline, rules.baseline, own.prior) }
            </p>
            <p id="rk-rules-ladder">
                { match (ladder, own.cap_bb) {
                    (Ladder::Cash, Some(cap)) => format!("Cash games: each hand counts what you won or lost in big blinds, capped at {} big blinds either way.", cap),
                    (Ladder::Cash, None) => "Cash games: each hand counts what you won or lost in big blinds.".to_string(),
                    (Ladder::Tournament, _) => "Tournaments: each completed event counts your finishing place against the size of the field: first is the best result, last the worst, the middle is neutral.".to_string(),
                } }
                { format!(" To qualify for a tier and a place you need {}.", rules.requirement(ladder)) }
            </p>
            <p>{"Only settled public games count. Private, password-protected and club games do not, and neither does joining, watching, registering or a cancelled tournament. Tournament hands do not also count as cash hands."}</p>
            <p id="rk-rules-count">{"Games are counted per player: a cash hand counts for the players who were dealt into it. Someone who sat down after the deal starts with the next hand, so two players at the same table can show different numbers of games."}</p>
            if !rules.tiers.is_empty() {
                <table class="rk-tiers" id="rk-tiers">
                    <caption>{"Tiers, by rating once qualified"}</caption>
                    <thead><tr><th scope="col">{"Tier"}</th><th scope="col">{"Rating from"}</th></tr></thead>
                    <tbody>
                        { for rules.tiers.iter().map(|tier| html! {
                            <tr data-tier={tier.name.clone()}><th scope="row">{ tier.label() }</th><td>{ tier.minimum }</td></tr>
                        }) }
                    </tbody>
                </table>
            }
            <p class="pg-note rk-note">{ format!("Rankings never change chips, stakes, seats, matchmaking, experience, prizes or cosmetics. They are separate from the statistics leaderboards and from club seasons. Rules version {}.", rules.version) }</p>
        </details>
    }
}

fn standing_panel(standing: &Standing, ladder: Ladder) -> Html {
    let tier = standing.tier.as_deref().map(tier_label);
    html! {
        <section class="pg-card rk-card rk-mine" id="rk-mine" aria-labelledby="rk-mine-title">
            <h2 id="rk-mine-title">{ format!("My standing: {}", ladder.label()) }</h2>
            <dl class="rk-figures">
                <div class="rk-figure"><dt>{"Rating"}</dt><dd id="rk-my-rating">{ standing.rating }</dd></div>
                <div class="rk-figure">
                    <dt>{ match ladder { Ladder::Cash => "Hands counted", Ladder::Tournament => "Tournaments counted" } }</dt>
                    <dd id="rk-my-games">{ standing.games }</dd>
                </div>
                <div class="rk-figure">
                    <dt>{"Tier"}</dt>
                    <dd id="rk-my-tier" data-provisional={standing.tier.is_none().to_string()}>
                        { tier.unwrap_or_else(|| "Provisional".to_string()) }
                    </dd>
                </div>
                if let Some(rank) = standing.final_rank {
                    <div class="rk-figure"><dt>{"Final place"}</dt><dd id="rk-my-final">{ ordinal(rank) }</dd></div>
                }
            </dl>
            if standing.champion {
                <p class="rk-champion" id="rk-champion">{"Season champion."}</p>
            }
            <p id="rk-my-qualified" data-qualified={standing.qualified.to_string()}>
                { standing.remaining_text().unwrap_or_else(|| "Qualified.".to_string()) }
            </p>
            if standing.tier.is_none() && !standing.qualified {
                <p class="pg-note rk-note">{"Provisional: a rating is kept from your first result, but a tier and a place come only once you qualify."}</p>
            }
            if !standing.recent_ratings.is_empty() {
                <p class="rk-recent-label" id="rk-recent-title">{ format!("Rating after each of your last {} results, oldest first", standing.recent_ratings.len()) }</p>
                <ol class="rk-recent" id="rk-recent" aria-labelledby="rk-recent-title">
                    { for standing.recent_ratings.iter().map(|rating| html! { <li>{ *rating }</li> }) }
                </ol>
            }
            <p class="rk-sharing" id="rk-sharing" data-opted-in={standing.opted_in.to_string()} data-public-profile={standing.public_profile.to_string()}>
                { standing.sharing_text() }
            </p>
        </section>
    }
}

#[function_component(RankingsPage)]
pub fn rankings_page() -> Html {
    let catalog = use_state(|| None::<Result<Catalog, Refusal>>);
    // `None`: the current season (the catalog's first).
    let season = use_state(|| None::<String>);
    let ladder = use_state(Ladder::default);
    let offset = use_state(|| 0u32);
    let reload = use_state(|| 0u32);
    let catalog_reload = use_state(|| 0u32);
    let view = use_state(|| View::Loading);
    let asking = use_state(|| None::<Asking>);
    let change = use_state(|| Change::Idle);
    let last_read = use_mut_ref(|| 0.0_f64);
    let me = auth_service::stored_user().map(|user| user.id.to_string());

    // The catalog: on arrival, and again when a season turned out to be gone.
    {
        let catalog = catalog.clone();
        use_effect_with(*catalog_reload, move |_| {
            spawn_local(async move { catalog.set(Some(ranking::catalog().await)) });
        });
    }

    let chosen: Option<String> = match (&*season, &*catalog) {
        (Some(id), Some(Ok(known))) if known.season(id).is_some() => Some(id.clone()),
        (_, Some(Ok(known))) => known.seasons.first().map(|season| season.id.clone()),
        _ => None,
    };

    // The selector shows what is really chosen, also when a choice was
    // taken back (a season that turned out to be gone).
    let season_select = use_node_ref();
    {
        let season_select = season_select.clone();
        use_effect_with((chosen.clone(), *catalog_reload, matches!(&*catalog, Some(Ok(_)))), move |(chosen, _, _)| {
            if let (Some(select), Some(id)) = (season_select.cast::<HtmlSelectElement>(), chosen) {
                if select.value() != *id {
                    select.set_value(id);
                }
            }
        });
    }

    // The board and my standing for what is chosen.
    {
        let (view, season, offset, catalog_reload, last_read) = (view.clone(), season.clone(), offset.clone(), catalog_reload.clone(), last_read.clone());
        use_effect_with((chosen.clone(), *ladder, *offset, *reload), move |(chosen, ladder, page_offset, _)| {
            let (chosen, ladder, page_offset) = (chosen.clone(), *ladder, *page_offset);
            if let Some(id) = chosen {
                // Whatever was shown belongs to another choice or an older
                // moment: it goes before the request does.
                view.set(View::Loading);
                *last_read.borrow_mut() = js_sys::Date::now();
                spawn_local(async move {
                    let (board, standing) = join(ranking::board(Some(&id), ladder, PAGE, page_offset), ranking::standing(Some(&id), ladder)).await;
                    match (board, standing) {
                        (Ok(board), Ok(standing)) => {
                            // A page past the end (the board shrank): back to the start.
                            if board.entries.is_empty() && board.offset > 0 {
                                offset.set(0);
                            } else {
                                view.set(View::Ready(Box::new((board, standing))));
                            }
                        }
                        (Err(refusal), _) | (_, Err(refusal)) => {
                            if refusal == Refusal::SeasonNotFound {
                                season.set(None);
                                catalog_reload.set(*catalog_reload + 1);
                            }
                            view.set(View::Failed(refusal));
                        }
                    }
                });
            }
        });
    }

    // Up to date again after a settled game, a change to the profile and on
    // returning to the page; never on a timer.
    {
        let (reload, last_read) = (reload.clone(), last_read.clone());
        use_effect_with((), move |_| {
            let window = web_sys::window().expect("window");
            let again = {
                let (reload, last_read) = (reload.clone(), last_read.clone());
                move || {
                    let now = js_sys::Date::now();
                    if now - *last_read.borrow() >= QUIET_MS {
                        *last_read.borrow_mut() = now;
                        reload.set((now as u64 % 1_000_000_007) as u32);
                    }
                }
            };
            let mut listeners = vec![
                EventListener::new(&window, crate::services::progression_service::PROGRESS_EVENT, { let again = again.clone(); move |_| again() }),
                EventListener::new(&window, "focus", { let again = again.clone(); move |_| again() }),
            ];
            if let Some(document) = window.document() {
                let seen = document.clone();
                listeners.push(EventListener::new(&document, "visibilitychange", move |_| {
                    if !seen.hidden() {
                        again();
                    }
                }));
            }
            move || drop(listeners)
        });
    }

    let on_season = {
        let (season, offset, asking, change) = (season.clone(), offset.clone(), asking.clone(), change.clone());
        Callback::from(move |event: Event| {
            let select: HtmlSelectElement = event.target_unchecked_into();
            season.set(Some(select.value()));
            offset.set(0);
            asking.set(None);
            change.set(Change::Idle);
        })
    };
    let pick_ladder = |wanted: Ladder| {
        let (ladder, offset) = (ladder.clone(), offset.clone());
        Callback::from(move |_: MouseEvent| {
            ladder.set(wanted);
            offset.set(0);
        })
    };
    let retry = {
        let (reload, catalog_reload, catalog) = (reload.clone(), catalog_reload.clone(), catalog.clone());
        Callback::from(move |_: MouseEvent| {
            if !matches!(&*catalog, Some(Ok(_))) {
                catalog.set(None);
                catalog_reload.set(*catalog_reload + 1);
            }
            reload.set(reload.wrapping_add(1));
        })
    };

    let header = html! {
        <header class="rk-header">
            <h1>{"Rankings"}</h1>
            <p class="rk-intro">{"A rating for public games, kept per calendar quarter. Your standing is private unless you choose to share it."}</p>
        </header>
    };

    let known = match &*catalog {
        None => {
            return html! {
                <main class="sp-page pg-page rk-page" id="main-content">
                    { header }
                    <p class="rk-loading" id="rk-loading" role="status">{"Reading the seasons…"}</p>
                </main>
            }
        }
        Some(Err(refusal)) => {
            return html! {
                <main class="sp-page pg-page rk-page" id="main-content">
                    { header }
                    <div class="pg-card rk-card rk-failed" id="rk-failed" role="alert">
                        <p>{ refusal.text() }</p>
                        <button type="button" class="btn btn-secondary" id="rk-retry" onclick={retry}>{"Try again"}</button>
                    </div>
                </main>
            }
        }
        Some(Ok(known)) => known.clone(),
    };
    let Some(chosen_id) = chosen else {
        return html! {
            <main class="sp-page pg-page rk-page" id="main-content">
                { header }
                <p class="pg-card rk-card" id="rk-no-seasons">{"The server lists no ranking season yet."}</p>
            </main>
        };
    };
    let chosen_season = known.season(&chosen_id).cloned();
    let season_text = ranking::season_label(&chosen_id);

    // The sharing question and its answer.
    let confirm = {
        let (asking, change, reload, id) = (asking.clone(), change.clone(), reload.clone(), chosen_id.clone());
        Callback::from(move |_: MouseEvent| {
            let Some(question) = *asking else { return };
            if *change == Change::Working {
                return;
            }
            change.set(Change::Working);
            let (asking, change, reload, id) = (asking.clone(), change.clone(), reload.clone(), id.clone());
            spawn_local(async move {
                let visible = question == Asking::Share;
                match ranking::set_visibility(&id, visible).await {
                    Ok(saved) => {
                        asking.set(None);
                        change.set(Change::Done(if saved { "Sharing is on for this season." } else { "Sharing is off for this season." }));
                        reload.set(reload.wrapping_add(1));
                    }
                    // Nothing is sent again by itself.
                    Err(refusal) => {
                        asking.set(None);
                        change.set(Change::Refused(refusal));
                        reload.set(reload.wrapping_add(1));
                    }
                }
            });
        })
    };
    let ask = |question: Asking| {
        let (asking, change) = (asking.clone(), change.clone());
        Callback::from(move |_: MouseEvent| {
            asking.set(Some(question));
            change.set(Change::Idle);
        })
    };
    let cancel = {
        let asking = asking.clone();
        Callback::from(move |_: MouseEvent| asking.set(None))
    };

    let sharing = |standing: &Standing| -> Html {
        let active = standing.season.is_active();
        let working = *change == Change::Working;
        let profile_link = html! { <Link<AppRoute> to={AppRoute::Profile}>{"Open the profile privacy setting on your profile page"}</Link<AppRoute>> };
        html! {
            <section class="pg-card rk-card rk-share" id="rk-share" aria-labelledby="rk-share-title">
                <h2 id="rk-share-title">{ format!("Sharing for {}", season_text) }</h2>
                <p class="pg-note rk-note">
                    {"Sharing is off at the start of every season and is one choice for both ladders of that season. While it is on and your profile is public, your display name, rating, tier, games counted and place appear on the boards once you qualify, including results from earlier in the same quarter."}
                </p>
                { match (*asking, standing.opted_in) {
                    (Some(Asking::Share), _) => html! {
                        <div class="rk-confirm" id="rk-confirm" role="group" aria-labelledby="rk-confirm-title">
                            <h3 id="rk-confirm-title">{ format!("Share your standing for {}?", season_text) }</h3>
                            <p>{ format!("Other players will be able to see your display name, rating, tier, games counted and place on both the cash and the tournament board for {}, including eligible play from earlier in this quarter. You can withdraw at any time; after the quarter ends you cannot join again.", season_text) }</p>
                            <div class="rk-actions">
                                <button type="button" class="btn btn-primary" id="rk-confirm-yes" onclick={confirm.clone()} disabled={working}>
                                    { if working { "Saving…" } else { "Yes, share both ladders" } }
                                </button>
                                <button type="button" class="btn btn-secondary" id="rk-confirm-no" onclick={cancel.clone()} disabled={working}>{"No, keep it private"}</button>
                            </div>
                        </div>
                    },
                    (Some(Asking::Withdraw), _) => html! {
                        <div class="rk-confirm" id="rk-confirm" role="group" aria-labelledby="rk-confirm-title">
                            <h3 id="rk-confirm-title">{ format!("Stop sharing for {}?", season_text) }</h3>
                            <p>
                                { "Your name and place are taken off both boards. Your rating and results are kept for you. " }
                                { if active { "You can share again while this season is in progress." } else { "This season is over: once withdrawn you cannot share it again." } }
                            </p>
                            <div class="rk-actions">
                                <button type="button" class="btn btn-primary" id="rk-confirm-yes" onclick={confirm.clone()} disabled={working}>
                                    { if working { "Saving…" } else { "Yes, stop sharing" } }
                                </button>
                                <button type="button" class="btn btn-secondary" id="rk-confirm-no" onclick={cancel.clone()} disabled={working}>{"No, leave it as it is"}</button>
                            </div>
                        </div>
                    },
                    (None, true) => html! {
                        <div class="rk-actions">
                            <button type="button" class="btn btn-secondary" id="rk-withdraw" onclick={ask(Asking::Withdraw)}>{"Stop sharing…"}</button>
                        </div>
                    },
                    (None, false) if !active => html! {
                        <p id="rk-share-closed">{"This season is over, so sharing can no longer be switched on."}</p>
                    },
                    (None, false) if !standing.public_profile => html! {
                        <p id="rk-needs-public">
                            {"Sharing needs a public profile, and yours is private. Whether to make it public is your decision; this page will not change it. "}
                            { profile_link.clone() }
                            {"."}
                        </p>
                    },
                    (None, false) => html! {
                        <div class="rk-actions">
                            <button type="button" class="btn btn-secondary" id="rk-share-on" onclick={ask(Asking::Share)}>{"Share my standing…"}</button>
                        </div>
                    },
                } }
                if standing.opted_in && !standing.public_profile && asking.is_none() {
                    <p id="rk-hidden-private">
                        {"Your choice to share is kept, but nothing is shown while your profile is private. "}
                        { profile_link.clone() }
                        {"."}
                    </p>
                }
                { match &*change {
                    Change::Done(text) => html! { <p class="rk-saved" id="rk-share-saved" role="status">{ *text }</p> },
                    Change::Refused(refusal) => html! {
                        <p class="rk-refused" id="rk-share-failed" role="alert">
                            { refusal.text() }
                            if *refusal == Refusal::PublicProfileRequired {
                                {" "}
                                { profile_link.clone() }
                                {"."}
                            }
                        </p>
                    },
                    _ => html! {},
                } }
            </section>
        }
    };

    let board_panel = |board: &Board| -> Html {
        let first = board.offset + 1;
        let last = board.offset + board.entries.len() as u32;
        let prev = {
            let offset = offset.clone();
            let to = board.offset.saturating_sub(board.limit.max(1));
            Callback::from(move |_: MouseEvent| offset.set(to))
        };
        let next = {
            let offset = offset.clone();
            let to = board.next_offset;
            Callback::from(move |_: MouseEvent| {
                if let Some(to) = to {
                    offset.set(to);
                }
            })
        };
        html! {
            <section class="pg-card rk-card rk-board" id="rk-board" aria-labelledby="rk-board-title">
                <h2 id="rk-board-title">{ format!("{}: {}", season_text, board.ladder.label()) }</h2>
                if board.entries.is_empty() {
                    <p id="rk-empty">{"Nobody has a shared place on this board yet. Players appear here once they qualify and choose to share."}</p>
                } else {
                    <div class="rk-table-wrap">
                        <table class="rk-table" id="rk-table">
                            <caption class="sr-only">{ format!("Places {} to {} of {}", first, last, board.total) }</caption>
                            <thead>
                                <tr>
                                    <th scope="col">{"Place"}</th>
                                    <th scope="col">{"Player"}</th>
                                    <th scope="col" class="num">{"Rating"}</th>
                                    <th scope="col">{"Tier"}</th>
                                    <th scope="col" class="num">{ match board.ladder { Ladder::Cash => "Hands", Ladder::Tournament => "Events" } }</th>
                                </tr>
                            </thead>
                            <tbody>
                                { for board.entries.iter().map(|entry| {
                                    let mine = me.as_deref() == Some(entry.player_id.as_str());
                                    html! {
                                        <tr class={classes!(mine.then_some("mine"))} data-player={entry.player_id.clone()} data-rank={entry.rank.to_string()}>
                                            <td class="rk-rank">{ entry.rank }</td>
                                            <th scope="row" class="rk-name">
                                                { if entry.display_name.is_empty() { "Player".to_string() } else { entry.display_name.clone() } }
                                                if mine { <span class="rk-you">{" (you)"}</span> }
                                            </th>
                                            <td class="num">{ entry.rating }</td>
                                            <td>{ entry.tier.as_deref().map(tier_label).unwrap_or_else(|| "–".to_string()) }</td>
                                            <td class="num">{ entry.games }</td>
                                        </tr>
                                    }
                                }) }
                            </tbody>
                        </table>
                    </div>
                    <p class="pg-note rk-note">{"Equal ratings share a place. The board can change between pages; reload it before relying on a position."}</p>
                    <nav class="rk-pager" aria-label="Board pages">
                        <button type="button" class="btn btn-secondary" id="rk-prev" onclick={prev} disabled={board.offset == 0}>{"Previous"}</button>
                        <span id="rk-range">{ format!("{} to {} of {}", first, last, board.total) }</span>
                        <button type="button" class="btn btn-secondary" id="rk-next" onclick={next} disabled={board.next_offset.is_none()}>{"Next"}</button>
                    </nav>
                }
            </section>
        }
    };

    html! {
        <main class="sp-page pg-page rk-page" id="main-content">
            { header }
            <section class="pg-card rk-card rk-choose" aria-label="Season and ladder">
                <div class="rk-field">
                    <label for="rk-season">{"Season"}</label>
                    <select class="form-input" id="rk-season" ref={season_select} onchange={on_season}>
                        { for known.seasons.iter().enumerate().map(|(index, season)| html! {
                            <option value={season.id.clone()} selected={season.id == chosen_id}>
                                { if index == 0 && season.is_active() { format!("{} (current)", season.label()) } else { season.label() } }
                            </option>
                        }) }
                    </select>
                </div>
                <div class="rk-ladders" role="group" aria-label="Ladder">
                    { for Ladder::ALL.into_iter().map(|option| html! {
                        <button type="button" class={classes!("rk-ladder", (*ladder == option).then_some("active"))}
                            id={format!("rk-ladder-{}", option.wire())} aria-pressed={(*ladder == option).to_string()} onclick={pick_ladder(option)}>
                            { option.label() }
                        </button>
                    }) }
                </div>
                if let Some(season) = &chosen_season {
                    <p class="pg-note rk-note" id="rk-season-dates" data-state={format!("{:?}", season.state)}>{ season_dates(season) }</p>
                }
            </section>

            { match &*view {
                View::Loading => html! { <p class="rk-loading" id="rk-loading" role="status">{"Reading the rankings…"}</p> },
                View::Failed(refusal) => html! {
                    <div class="pg-card rk-card rk-failed" id="rk-failed" role="alert" data-clears={refusal.clears_names().to_string()}>
                        <p>{ refusal.text() }</p>
                        <button type="button" class="btn btn-secondary" id="rk-retry" onclick={retry.clone()}>{"Try again"}</button>
                    </div>
                },
                View::Ready(both) => {
                    let (board, standing) = (&both.0, &both.1);
                    html! {
                        <>
                            { standing_panel(standing, *ladder) }
                            { sharing(standing) }
                            { board_panel(board) }
                        </>
                    }
                }
            } }

            { rules_panel(&known, *ladder) }
        </main>
    }
}
