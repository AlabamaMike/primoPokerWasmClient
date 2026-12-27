use yew::prelude::*;

use super::lobby_data::{self, format_chips, signed_chips, LeaderRow};

#[derive(Properties, PartialEq)]
pub struct LeaderboardProps {
    pub my_id: String,
    /// Open a player's profile: `(id, name)`.
    pub on_select: Callback<(String, String)>,
}

/// The top of the server's all-time leaderboard (ranked by net winnings).
/// Loaded when the lobby opens and again on request; hidden when the server
/// has no leaderboard.
#[function_component(Leaderboard)]
pub fn leaderboard(props: &LeaderboardProps) -> Html {
    let rows = use_state(|| None::<Option<Vec<LeaderRow>>>);
    let reload = use_state(|| 0u32);
    {
        let rows = rows.clone();
        use_effect_with(*reload, move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                rows.set(Some(lobby_data::fetch_leaderboard().await));
            });
        });
    }
    let on_reload = {
        let (reload, rows) = (reload.clone(), rows.clone());
        Callback::from(move |_: MouseEvent| {
            rows.set(None);
            reload.set(*reload + 1);
        })
    };

    let body = match &*rows {
        None => html! { <p class="leaderboard-empty" role="status">{"Loading…"}</p> },
        // No leaderboard on this server: show nothing at all.
        Some(None) => return html! {},
        Some(Some(list)) if list.is_empty() => html! {
            <p class="leaderboard-empty">{"Nobody has finished a hand yet."}</p>
        },
        Some(Some(list)) => html! {
            <ol class="leaderboard-list">
                { for list.iter().map(|row| {
                    let select = {
                        let callback = props.on_select.clone();
                        let named = (row.player_id.clone(), row.name.clone());
                        Callback::from(move |_: MouseEvent| callback.emit(named.clone()))
                    };
                    let mine = row.player_id == props.my_id;
                    html! {
                        <li key={row.player_id.clone()}>
                            <button type="button" class={classes!("leaderboard-row", mine.then_some("mine"))} onclick={select}
                                title="Show what is known about this player">
                                <span class="leaderboard-rank">{row.rank}</span>
                                <span class="leaderboard-name">
                                    {&row.name}
                                    if mine { <span class="player-row-you">{" (you)"}</span> }
                                    <span class="leaderboard-hands">
                                        {format!("{} hand{}", format_chips(row.hands_played), if row.hands_played == 1 { "" } else { "s" })}
                                    </span>
                                </span>
                                <span class={classes!("leaderboard-winnings", (row.winnings < 0).then_some("down"), (row.winnings > 0).then_some("up"))}>
                                    {signed_chips(row.winnings)}
                                </span>
                            </button>
                        </li>
                    }
                }) }
            </ol>
        },
    };

    html! {
        <section class="leaderboard" aria-label="Leaderboard">
            <div class="leaderboard-head">
                <h3>{"Leaderboard"}</h3>
                <button type="button" class="sidebar-collapse" onclick={on_reload} disabled={rows.is_none()}>{"Reload"}</button>
            </div>
            <p class="leaderboard-sub">{"Net chips won, all time"}</p>
            {body}
        </section>
    }
}
