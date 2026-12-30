// One completed hand: board, players, betting round by round, pots,
// refunds and the hands shown at showdown.
use std::collections::HashMap;

use yew::prelude::*;
use yew_router::prelude::*;

use super::{card, cards, describe, hand_rank, hand_time, my_id, net_result};
use crate::services::history_service::{self, HandRecord, STREETS};
use crate::types::AppRoute;
use crate::utils::format;

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Ready(Box<HandRecord>),
    /// Unknown, expired or not this player's hand; the server does not say which.
    NotAvailable,
    Failed(String),
}

#[derive(Properties, PartialEq)]
pub struct HandDetailProps {
    pub game_id: String,
}

/// `/hands/:game_id`.
#[function_component(HandDetailPage)]
pub fn hand_detail_page(props: &HandDetailProps) -> Html {
    let loaded = use_state(|| Loaded::Loading);
    let names = use_state(HashMap::<String, String>::new);
    let title = use_state(|| None::<String>);
    let attempt = use_state(|| 0u32);

    {
        let (loaded, names, title) = (loaded.clone(), names.clone(), title.clone());
        use_effect_with((props.game_id.clone(), *attempt), move |(game_id, _)| {
            let game_id = game_id.clone();
            loaded.set(Loaded::Loading);
            names.set(HashMap::new());
            title.set(None);
            wasm_bindgen_futures::spawn_local(async move {
                match history_service::fetch_hand(&game_id).await {
                    Ok(Some(hand)) => {
                        // Current records name the table and every player
                        // themselves; the lookups are for older records.
                        let recorded_title = hand.recorded_title();
                        let recorded_names = hand.recorded_names();
                        let complete = recorded_names.len() == hand.players.len();
                        title.set(recorded_title.clone());
                        names.set(recorded_names);
                        loaded.set(Loaded::Ready(Box::new(hand.clone())));
                        if recorded_title.is_none() {
                            title.set(history_service::table_title(&hand.table_id).await);
                        }
                        if !complete {
                            names.set(history_service::player_names(&hand).await);
                        }
                    }
                    Ok(None) => loaded.set(Loaded::NotAvailable),
                    Err(error) => loaded.set(Loaded::Failed(describe(&error))),
                }
            });
        });
    }

    let on_retry = {
        let attempt = attempt.clone();
        Callback::from(move |_: MouseEvent| attempt.set(*attempt + 1))
    };
    let back = html! {
        <Link<AppRoute> to={AppRoute::Hands} classes="hh-back">{"← My hands"}</Link<AppRoute>>
    };

    let body = match &*loaded {
        Loaded::Loading => html! {
            <div class="hh-state" role="status">
                <div class="spinner" aria-hidden="true"></div>
                <p>{"Loading the hand…"}</p>
            </div>
        },
        Loaded::NotAvailable => html! {
            <div class="hh-state hh-missing">
                <h1>{"Hand not available"}</h1>
                <p>{"This hand cannot be shown. It may be older than 90 days, it may be a hand you were not dealt in, or the ID may be wrong."}</p>
                <Link<AppRoute> to={AppRoute::Hands} classes="btn btn-primary">{"Back to my hands"}</Link<AppRoute>>
            </div>
        },
        Loaded::Failed(error) => html! {
            <div class="hh-state" role="alert">
                <p>{format!("Could not load this hand: {}", error)}</p>
                <button type="button" class="btn btn-secondary" onclick={on_retry}>{"Try again"}</button>
            </div>
        },
        Loaded::Ready(hand) => hand_view(hand, &names, title.as_deref()),
    };

    html! {
        <div class="hh-page hh-detail">
            {back}
            {body}
        </div>
    }
}

fn hand_view(hand: &HandRecord, names: &HashMap<String, String>, title: Option<&str>) -> Html {
    let me = my_id();
    let name = |player_id: &str| -> String {
        names
            .get(player_id)
            .cloned()
            .unwrap_or_else(|| history_service::short_player(player_id))
    };
    let who = |player_id: &str| -> Html {
        let is_me = player_id == me;
        html! {
            <span class={classes!("hh-player", is_me.then_some("me"))}>
                {name(player_id)}
                if is_me { <span class="hh-you">{" (you)"}</span> }
            </span>
        }
    };
    let whole = |amount: f64| format::chips(amount.round() as i64);

    let heading = match hand.hand_number {
        Some(number) => format!("Hand #{}", format::chips(number as i64)),
        None => "Hand".to_string(),
    };
    let place = match (title, hand.is_tournament()) {
        (Some(title), _) => title.to_string(),
        (None, true) => "Tournament".to_string(),
        (None, false) => "Cash table".to_string(),
    };
    let my_net = hand.net_for(&me);
    // Older records do not say where anyone sat.
    let seated = hand.players.iter().any(|player| player.seat.is_some());
    let unnamed = hand.players.iter().any(|player| !names.contains_key(&player.id));
    let my_refund = hand.refund_for(&me);

    let streets = STREETS.iter().filter_map(|(phase, label, visible)| {
        let actions: Vec<_> = hand.actions_in(phase).collect();
        let dealt = hand.community_cards.len() >= *visible && *visible > 0;
        if actions.is_empty() && !dealt && *phase != "pre_flop" {
            return None;
        }
        let board = dealt.then(|| {
            // The flop shows three cards; turn and river add one each.
            let from = if *visible == 3 { 0 } else { visible - 1 };
            cards(&hand.community_cards[from..*visible])
        });
        Some(html! {
            <section class="hh-street" key={*phase}>
                <h3>
                    <span>{*label}</span>
                    { board.unwrap_or_default() }
                </h3>
                <ol class="hh-actions">
                    if *phase == "pre_flop" {
                        if let Some(posts) = &hand.blind_posts {
                            // What was actually posted.
                            { for posts.iter().map(|post| html! {
                                <li class="hh-forced" data-testid="blind-post">
                                    {who(&post.player_id)}{" "}{history_service::post_text(post, hand.nominal(post))}
                                </li>
                            }) }
                        } else {
                            // An older record: it names the blind seats but
                            // not what they posted, and that is not guessed.
                            if let Some(id) = &hand.small_blind_id {
                                <li class="hh-forced" data-testid="blind-seat">{who(id)}{" is the small blind"}</li>
                            }
                            if let Some(id) = &hand.big_blind_id {
                                <li class="hh-forced" data-testid="blind-seat">{who(id)}{" is the big blind"}</li>
                            }
                            <li class="hh-forced hh-older-note">
                                {format!("This older record does not say how much each blind posted (the blinds were {}).", hand.blinds())}
                            </li>
                        }
                    }
                    { for actions.iter().map(|action| html! {
                        <li class={classes!(action.automatic.then_some("hh-auto"))}>
                            {who(&action.player_id)}
                            {" "}
                            {history_service::action_text(action)}
                            if action.automatic {
                                <span class="hh-auto-mark" title="Made by the server when the player's time ran out">{" (automatic)"}</span>
                            }
                        </li>
                    }) }
                    if actions.is_empty() && *phase != "pre_flop" {
                        <li class="hh-forced">{"No betting"}</li>
                    }
                </ol>
            </section>
        })
    });

    html! {
        <>
            <header class="hh-detail-header">
                <div>
                    <h1>{heading}</h1>
                    <p class="hh-sub">
                        <span class="hh-place-name">{place}</span>
                        {" · "}{hand_time(hand)}
                    </p>
                </div>
                // Only a hand the player was dealt into can be replayed.
                if hand.player(&me).is_some() {
                    <Link<AppRoute>
                        to={AppRoute::HandReplay { id: hand.game_id.clone() }}
                        classes="hh-replay-link"
                    >
                        <span aria-hidden="true">{"▶ "}</span>{"Replay this hand"}
                    </Link<AppRoute>>
                }
                if let Some(net) = my_net {
                    <div class="hh-my-result" data-testid="my-result">
                        <span class="hh-my-result-label">{"My result"}</span>
                        {net_result(net)}
                        if my_refund > 0 {
                            <span class="hh-sub">{format!("{} unmatched chips returned", format::chips(my_refund))}</span>
                        }
                    </div>
                }
            </header>

            <dl class="hh-facts">
                <div><dt>{"Game"}</dt><dd>{history_service::game_label(&hand.game_type)}</dd></div>
                <div><dt>{"Format"}</dt><dd>{history_service::format_label(&hand.format)}</dd></div>
                <div><dt>{"Blinds"}</dt><dd>{hand.blinds()}</dd></div>
                <div><dt>{"Total pot"}</dt><dd>{whole(hand.pot)}</dd></div>
                if let Some(round) = hand.round {
                    <div><dt>{"Tournament round"}</dt><dd>{round}</dd></div>
                }
                if let Some(table) = hand.table_number {
                    <div><dt>{"Tournament table"}</dt><dd>{table}</dd></div>
                }
                <div><dt>{"Ended"}</dt><dd>{ if hand.went_to_showdown() { "Showdown" } else { "No showdown" } }</dd></div>
            </dl>

            if hand.truncated {
                <p class="hh-notice" role="note">
                    {"This hand had more actions than the server records, so the betting below is incomplete. The pots, awards and results include every action."}
                </p>
            }

            <section class="hh-card-section" aria-labelledby="hh-board-title">
                <h2 id="hh-board-title">{"Board"}</h2>
                if hand.community_cards.is_empty() {
                    <p class="hh-sub">{"The hand ended before the flop."}</p>
                } else {
                    <div class="hh-board">{ for hand.community_cards.iter().map(card) }</div>
                }
            </section>

            <section class="hh-card-section" aria-labelledby="hh-players-title">
                <h2 id="hh-players-title">{"Players"}</h2>
                if unnamed {
                    <p class="hh-sub hh-older-note" data-testid="unnamed-note">
                        {"This older record does not name every player; those are shown by a short ID."}
                    </p>
                }
                <div class="hh-table-wrap">
                    <table class="hh-table hh-players">
                        <thead>
                            <tr>
                                <th scope="col">{"Player"}</th>
                                if seated {
                                    <th scope="col" class="num">{"Seat"}</th>
                                }
                                <th scope="col">{"Shown cards"}</th>
                                <th scope="col" class="num">{"Put in"}</th>
                                <th scope="col" class="num">{"Won"}</th>
                                <th scope="col" class="num">{"Result"}</th>
                            </tr>
                        </thead>
                        <tbody>
                            { for hand.players.iter().map(|player| {
                                let shown = hand.shown_cards(&player.id);
                                let hand_name = shown.and_then(|hole| {
                                    hand_rank::describe_for(&hand.game_type, hole, &hand.community_cards)
                                });
                                let refund = hand.refund_for(&player.id);
                                html! {
                                    <tr key={player.id.clone()} class={classes!((player.id == me).then_some("hh-me-row"))}>
                                        <td data-label="Player">
                                            {who(&player.id)}
                                            { for hand.positions(&player.id).into_iter().map(|position| html! {
                                                <span class="hh-tag">{position}</span>
                                            }) }
                                        </td>
                                        if seated {
                                            <td class="num" data-label="Seat">
                                                { player.seat.map(|seat| (seat + 1).to_string()).unwrap_or_else(|| "–".to_string()) }
                                            </td>
                                        }
                                        <td data-label="Shown cards">
                                            { match shown {
                                                Some(hole) => html! {
                                                    <>
                                                        {cards(hole)}
                                                        if let Some(hand_name) = hand_name {
                                                            <span class="hh-hand-name">{hand_name}</span>
                                                        }
                                                    </>
                                                },
                                                None => html! { <span class="hh-sub">{"Not shown"}</span> },
                                            } }
                                        </td>
                                        <td class="num" data-label="Put in">
                                            {whole(player.paid)}
                                            if refund > 0 {
                                                <span class="hh-sub hh-refund-note">{format!(" (+{} returned)", format::chips(refund))}</span>
                                            }
                                        </td>
                                        <td class="num" data-label="Won">{whole(player.award)}</td>
                                        <td class="num" data-label="Result">{net_result(player.net())}</td>
                                    </tr>
                                }
                            }) }
                        </tbody>
                    </table>
                </div>
            </section>

            <section class="hh-card-section" aria-labelledby="hh-betting-title">
                <h2 id="hh-betting-title">{"Betting"}</h2>
                <p class="hh-sub">{"Amounts are the chips each action added."}</p>
                <div class="hh-streets">{ for streets }</div>
            </section>

            <section class="hh-card-section" aria-labelledby="hh-pots-title">
                <h2 id="hh-pots-title">{"Pots"}</h2>
                <ul class="hh-pots">
                    { for hand.pots.iter().enumerate().map(|(index, pot)| html! {
                        <li>
                            <span class="hh-pot-name">{history_service::pot_label(index, hand.pots.len())}</span>
                            <span class="hh-pot-amount">{whole(pot.amount)}</span>
                            <span class="hh-pot-awards">
                                { for pot.awards.iter().enumerate().map(|(n, award)| html! {
                                    <span>
                                        if n > 0 { {", "} }
                                        {who(&award.player_id)}
                                        {format!(" wins {}", whole(award.amount))}
                                    </span>
                                }) }
                                if pot.awards.is_empty() {
                                    <span class="hh-sub">{"No award recorded"}</span>
                                }
                            </span>
                            if pot.eligible.len() > 1 {
                                <span class="hh-sub hh-eligible">
                                    {"Contested by "}
                                    { for pot.eligible.iter().enumerate().map(|(n, id)| html! {
                                        <span>if n > 0 { {", "} }{name(id)}</span>
                                    }) }
                                </span>
                            }
                        </li>
                    }) }
                    { for hand.refunds.iter().map(|refund| html! {
                        <li class="hh-refund">
                            <span class="hh-pot-name">{"Returned"}</span>
                            <span class="hh-pot-amount">{whole(refund.amount)}</span>
                            <span class="hh-pot-awards">{who(&refund.player_id)}{" gets back an unmatched bet"}</span>
                        </li>
                    }) }
                </ul>
            </section>

            <p class="hh-id">
                {"Hand ID "}<code>{&hand.game_id}</code>
            </p>
        </>
    }
}
