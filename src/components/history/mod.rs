// Hand history: the "My hands" list (`/hands`) and one hand in detail
// (`/hands/:game_id`). Data comes from `services::history_service`.
use std::collections::HashMap;

use web_sys::HtmlInputElement;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::auth::NETWORK_DOWN_MESSAGE;
use crate::services::auth_service;
use crate::services::history_service::{self, FormatFilter, GameFilter, HandRecord, PAGE_SIZE};
use crate::services::protocol::CardDto;
use crate::types::{AppRoute, PokerError};
use crate::utils::format;

mod detail;
mod replay;
// The table page's hand namer, reused for showdown hands. It is private to
// the game module, so the same source file is compiled here as well.
#[allow(dead_code)]
use crate::components::game::hand_rank;

pub use detail::HandDetailPage;
pub use replay::HandReplayPage;

fn describe(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::AuthenticationError(_) => "Your session has ended. Please sign in again.".to_string(),
        PokerError::GameError(message) => message.clone(),
        _ => "The server sent a reply this page did not understand.".to_string(),
    }
}

fn my_id() -> String {
    auth_service::stored_user()
        .map(|user| user.id.to_string())
        .unwrap_or_default()
}

/// A playing card as text, e.g. "K♠", coloured by suit.
fn card(card: &CardDto) -> Html {
    html! {
        <span
            class={classes!("hh-card", card.is_red().then_some("red"))}
            aria-label={card.spoken()}
        >
            <span aria-hidden="true">{card.short()}</span>
        </span>
    }
}

fn cards(list: &[CardDto]) -> Html {
    html! { <span class="hh-cards">{ for list.iter().map(card) }</span> }
}

/// A net result with its sign, coloured: "+305", "−305", "0".
fn net_result(net: i64) -> Html {
    let class = match net {
        n if n > 0 => "hh-net won",
        n if n < 0 => "hh-net lost",
        _ => "hh-net even",
    };
    let spoken = match net {
        n if n > 0 => format!("won {}", format::chips(n)),
        n if n < 0 => format!("lost {}", format::chips(-n)),
        _ => "broke even".to_string(),
    };
    html! {
        <span class={class}>
            <span aria-hidden="true">{format::signed_chips(net)}</span>
            <span class="sr-only">{spoken}</span>
        </span>
    }
}

fn hand_time(hand: &HandRecord) -> String {
    hand.completed_text()
        .map(|text| format::timestamp(&text))
        .unwrap_or_else(|| "Unknown time".to_string())
}

#[derive(Clone, PartialEq)]
enum ListState {
    Loading,
    Ready,
    LoadingMore,
    Failed(String),
    MoreFailed(String),
}

/// Form to open a hand from a pasted game id.
#[function_component(OpenById)]
fn open_by_id() -> Html {
    let value = use_state(String::new);
    let error = use_state(|| None::<String>);
    let navigator = use_navigator();

    let on_input = {
        let (value, error) = (value.clone(), error.clone());
        Callback::from(move |event: InputEvent| {
            let input: HtmlInputElement = event.target_unchecked_into();
            value.set(input.value());
            error.set(None);
        })
    };
    let on_submit = {
        let (value, error) = (value.clone(), error.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let id = value.trim().to_string();
            if id.is_empty() {
                error.set(Some("Paste a hand ID first".to_string()));
            } else if !history_service::is_game_id(&id) {
                error.set(Some("That does not look like a hand ID".to_string()));
            } else if let Some(navigator) = &navigator {
                navigator.push(&AppRoute::Hand { game_id: id.to_lowercase() });
            }
        })
    };

    html! {
        <form class="hh-open" onsubmit={on_submit} novalidate=true>
            <label for="hand-id" class="form-label">{"Open a hand by ID"}</label>
            <div class="hh-open-row">
                <input
                    id="hand-id"
                    class="form-input"
                    type="text"
                    spellcheck="false"
                    autocomplete="off"
                    placeholder="Hand ID"
                    value={(*value).clone()}
                    oninput={on_input}
                    aria-invalid={error.is_some().then_some("true")}
                    aria-describedby={error.is_some().then_some("hand-id-error")}
                />
                <button type="submit" class="btn btn-secondary">{"Open"}</button>
            </div>
            if let Some(message) = &*error {
                <p class="error-text" id="hand-id-error" role="alert">{message}</p>
            }
        </form>
    }
}

/// `/hands`: the signed-in player's completed hands, newest first.
#[function_component(HandsPage)]
pub fn hands_page() -> Html {
    let hands = use_state(Vec::<HandRecord>::new);
    let next_offset = use_state(|| None::<u32>);
    let state = use_state(|| ListState::Loading);
    // Names looked up for older records that do not carry `tableName`, by
    // table id. Current records need no lookup.
    let titles = use_state(HashMap::<String, String>::new);
    // The filters are applied by the server: changing one loads the list
    // again from the top.
    let filter = use_state(FormatFilter::default);
    let game = use_state(GameFilter::default);
    // Counts list requests, so an answer for filters since changed is dropped.
    let latest = use_mut_ref(|| 0u32);
    let filters_shown = use_mut_ref(|| false);
    let me = use_memo((), |_| my_id());

    // Load one page and append it; then look up names for its tables.
    let load = {
        let (hands, next_offset, state, titles, latest) =
            (hands.clone(), next_offset.clone(), state.clone(), titles.clone(), latest.clone());
        move |offset: u32, filter: FormatFilter, game: GameFilter| {
            let (hands, next_offset, state, titles, latest) =
                (hands.clone(), next_offset.clone(), state.clone(), titles.clone(), latest.clone());
            let first = offset == 0;
            let request = {
                let mut latest = latest.borrow_mut();
                *latest += 1;
                *latest
            };
            state.set(if first { ListState::Loading } else { ListState::LoadingMore });
            wasm_bindgen_futures::spawn_local(async move {
                let answer = history_service::fetch_hands(PAGE_SIZE, offset, filter, game).await;
                if *latest.borrow() != request {
                    return;
                }
                match answer {
                    Ok(page) => {
                        let mut all = if first { Vec::new() } else { (*hands).clone() };
                        // A hand finished since the last page shifts the
                        // offsets; do not list anything twice. The filter
                        // check only matters if a server ignores the filter.
                        for hand in page.hands {
                            if filter.admits(&hand) && game.admits(&hand) && !all.iter().any(|known| known.game_id == hand.game_id) {
                                all.push(hand);
                            }
                        }
                        let mut table_ids: Vec<String> = Vec::new();
                        for hand in &all {
                            if hand.recorded_title().is_some() {
                                continue;
                            }
                            if !hand.table_id.is_empty() && !table_ids.contains(&hand.table_id) {
                                table_ids.push(hand.table_id.clone());
                            }
                        }
                        hands.set(all);
                        next_offset.set(if page.has_more { page.next_offset } else { None });
                        state.set(ListState::Ready);

                        let mut known = (*titles).clone();
                        for table_id in table_ids {
                            if known.contains_key(&table_id) {
                                continue;
                            }
                            if let Some(title) = history_service::table_title(&table_id).await {
                                known.insert(table_id, title);
                                titles.set(known.clone());
                            }
                        }
                    }
                    Err(error) => {
                        let text = history_service::query_refusal(&error).unwrap_or_else(|| describe(&error));
                        state.set(if first { ListState::Failed(text) } else { ListState::MoreFailed(text) })
                    }
                }
            });
        }
    };

    {
        let load = load.clone();
        use_effect_with((*filter, *game), move |(filter, game)| load(0, *filter, *game));
    }

    let on_retry = {
        let (load, filter, game) = (load.clone(), filter.clone(), game.clone());
        Callback::from(move |_: MouseEvent| load(0, *filter, *game))
    };
    let on_more = {
        let (load, next_offset, filter, game) = (load.clone(), next_offset.clone(), filter.clone(), game.clone());
        Callback::from(move |_: MouseEvent| {
            if let Some(offset) = *next_offset {
                load(offset, *filter, *game);
            }
        })
    };

    let row = |hand: &HandRecord| {
        let title = hand.recorded_title().or_else(|| titles.get(&hand.table_id).cloned());
        let opponents = history_service::opponents_text(&hand.opponents(&me));
        let place = match (&title, hand.is_tournament()) {
            (Some(title), _) => title.clone(),
            (None, true) => "Tournament".to_string(),
            (None, false) => "Cash table".to_string(),
        };
        let net = hand.net_for(&me);
        let to = AppRoute::Hand { game_id: hand.game_id.clone() };
        html! {
            <tr key={hand.game_id.clone()}>
                <td class="hh-when" data-label="When">
                    <Link<AppRoute> to={to}>{hand_time(hand)}</Link<AppRoute>>
                </td>
                <td class="hh-place" data-label="Table">
                    <span class="hh-place-name">{place}</span>
                    <span class={classes!("hh-tag", hand.is_tournament().then_some("tournament"))}>
                        {history_service::format_label(&hand.format)}
                    </span>
                    if !opponents.is_empty() {
                        <span class="hh-opponents" data-testid="opponents">{opponents}</span>
                    }
                </td>
                <td data-label="Game">{history_service::game_label(&hand.game_type)}</td>
                <td class="num" data-label="Blinds">{hand.blinds()}</td>
                <td class="num" data-label="Pot">{format::chips(hand.pot.round() as i64)}</td>
                <td class="num hh-result" data-label="My result">
                    { match net {
                        Some(net) => net_result(net),
                        None => html! { <span class="hh-net even">{"–"}</span> },
                    } }
                </td>
                <td data-label="Ended">
                    { if hand.went_to_showdown() { "Showdown" } else { "No showdown" } }
                </td>
                <td class="hh-replay-cell" data-label="Replay">
                    // Only a hand the player was dealt into can be replayed.
                    if hand.player(&me).is_some() {
                        <Link<AppRoute>
                            to={AppRoute::HandReplay { id: hand.game_id.clone() }}
                            classes="hh-replay-link"
                        >
                            <span aria-hidden="true">{"▶ "}</span>{"Replay"}
                            <span class="sr-only">{format!(" the hand of {}", hand_time(hand))}</span>
                        </Link<AppRoute>>
                    }
                </td>
            </tr>
        }
    };

    let filtered = *filter != FormatFilter::All || *game != GameFilter::All;
    // The filters stay on screen once there has been something to filter.
    let show_filters = filtered || (!hands.is_empty() && *state != ListState::Loading) || *filters_shown.borrow();
    *filters_shown.borrow_mut() = show_filters;
    let game_button = |value: GameFilter, label: &'static str, id: &'static str| {
        let game = game.clone();
        let pressed = *game == value;
        html! {
            <button
                type="button"
                {id}
                class={classes!("hh-filter", pressed.then_some("active"))}
                aria-pressed={if pressed { "true" } else { "false" }}
                onclick={Callback::from(move |_: MouseEvent| game.set(value))}
            >{label}</button>
        }
    };
    let filter_button = |value: FormatFilter, label: &'static str, id: &'static str| {
        let filter = filter.clone();
        let pressed = *filter == value;
        html! {
            <button
                type="button"
                {id}
                class={classes!("hh-filter", pressed.then_some("active"))}
                aria-pressed={if pressed { "true" } else { "false" }}
                onclick={Callback::from(move |_: MouseEvent| filter.set(value))}
            >{label}</button>
        }
    };
    // "cash-game Omaha ", for "No cash-game Omaha hands".
    let filter_name = format!(
        "{}{}",
        match *filter {
            FormatFilter::All => "",
            FormatFilter::Cash => "cash-game ",
            FormatFilter::Tournament => "tournament ",
        },
        match *game {
            GameFilter::All => "",
            GameFilter::Holdem => "Hold'em ",
            GameFilter::Omaha => "Omaha ",
        }
    );
    let filters = html! {
        <div class="hh-filter-bar">
            <div class="hh-filters" role="group" aria-label="Show hands from">
                {filter_button(FormatFilter::All, "All", "hands-filter-all")}
                {filter_button(FormatFilter::Cash, "Cash games", "hands-filter-cash")}
                {filter_button(FormatFilter::Tournament, "Tournaments", "hands-filter-tournament")}
            </div>
            <div class="hh-filters" role="group" aria-label="Show hands of">
                {game_button(GameFilter::All, "Any game", "hands-game-all")}
                {game_button(GameFilter::Holdem, "Hold'em", "hands-game-holdem")}
                {game_button(GameFilter::Omaha, "Omaha", "hands-game-omaha")}
            </div>
        </div>
    };

    html! {
        <div class="hh-page">
            <header class="hh-header">
                <div>
                    <h1>{"My hands"}</h1>
                    <p class="hh-sub">{"Completed hands you were dealt in, newest first. The server keeps the last 90 days."}</p>
                </div>
                <OpenById />
            </header>

            if show_filters {
                {filters}
            }
            { match &*state {
                ListState::Loading => html! {
                    <div class="hh-state" role="status">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Loading your hands…"}</p>
                    </div>
                },
                ListState::Failed(error) => html! {
                    <div class="hh-state" role="alert">
                        <p>{format!("Could not load your hands: {}", error)}</p>
                        <button type="button" class="btn btn-secondary" onclick={on_retry.clone()}>{"Try again"}</button>
                    </div>
                },
                _ if hands.is_empty() && filtered => html! {
                    <div class="hh-state hh-empty" data-testid="hands-none-match">
                        <p>{format!("No {}hands in the last 90 days.", filter_name)}</p>
                    </div>
                },
                _ if hands.is_empty() => html! {
                    <div class="hh-state hh-empty">
                        <p>{"No hands yet."}</p>
                        <p class="hh-sub">{"Hands you play at cash tables and in tournaments appear here once they finish."}</p>
                        <Link<AppRoute> to={AppRoute::Lobby} classes="btn btn-primary">{"Find a table"}</Link<AppRoute>>
                    </div>
                },
                _ => html! {
                    <>
                        <div class="hh-table-wrap">
                            <table class="hh-table">
                                <caption class="sr-only">{"Completed hands, newest first"}</caption>
                                <thead>
                                    <tr>
                                        <th scope="col">{"When"}</th>
                                        <th scope="col">{"Table"}</th>
                                        <th scope="col">{"Game"}</th>
                                        <th scope="col" class="num">{"Blinds"}</th>
                                        <th scope="col" class="num">{"Pot"}</th>
                                        <th scope="col" class="num">{"My result"}</th>
                                        <th scope="col">{"Ended"}</th>
                                        <th scope="col">{"Replay"}</th>
                                    </tr>
                                </thead>
                                <tbody>{ for hands.iter().map(row) }</tbody>
                            </table>
                        </div>
                        <div class="hh-more">
                            <p class="hh-count" role="status">
                                { match (hands.len(), next_offset.is_some()) {
                                    (1, false) => format!("1 {}hand", filter_name),
                                    (count, false) => format!("{} {}hands", count, filter_name),
                                    (count, true) => format!("Showing the latest {} {}hands", count, filter_name),
                                } }
                            </p>
                            if let ListState::MoreFailed(error) = &*state {
                                <p class="error-text" role="alert">{format!("Could not load more hands: {}", error)}</p>
                            }
                            if next_offset.is_some() {
                                <button
                                    type="button"
                                    class="btn btn-secondary"
                                    id="hands-more"
                                    onclick={on_more.clone()}
                                    disabled={*state == ListState::LoadingMore}
                                >
                                    { if *state == ListState::LoadingMore { "Loading…" } else { "Load more" } }
                                </button>
                            }
                        </div>
                    </>
                },
            } }
        </div>
    }
}
