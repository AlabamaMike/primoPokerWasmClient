use yew::prelude::*;

use super::controls::input_value;
use super::friend_button::FriendControls;
use super::lobby_data::{format_chips, initial, Relation, SeenPlayer, SocialAction, SocialView};

#[derive(Properties, PartialEq)]
pub struct PlayerSidebarProps {
    /// Everyone known to be seated at a table (the signed-in player included),
    /// from the latest table lookups.
    pub players: Vec<SeenPlayer>,
    /// Friends, requests and (old backend) browser-only favourites.
    pub social: SocialView,
    pub my_id: String,
    /// The table list has been loaded at least once.
    pub loaded: bool,
    /// The list is the server's public listing rather than remembered tables.
    pub public_listing: bool,
    pub on_player_select: Callback<String>,
    pub on_action: Callback<SocialAction>,
}

#[derive(Clone, Copy, PartialEq)]
enum SidebarTab {
    AtTables,
    Friends,
}

/// One row: a player, where they sit, and the friend action that applies.
struct Row {
    id: String,
    name: String,
    detail: String,
    /// Gold avatar: seated somewhere, or an online friend.
    lit: bool,
    online: bool,
    relation: Relation,
}

#[function_component(PlayerSidebar)]
pub fn player_sidebar(props: &PlayerSidebarProps) -> Html {
    let tab = use_state(|| SidebarTab::AtTables);
    let search = use_state(String::new);
    let collapsed = use_state(|| false);

    let social = &props.social;
    let server_friends = social.server == Some(true);
    let others = props.players.iter().filter(|player| player.id != props.my_id).count();
    let seat_detail = |player: &SeenPlayer| match player.seats.as_slice() {
        [] => String::new(),
        [seat] => format!("{} · {} chips", seat.table_name, format_chips(seat.chips)),
        seats => format!("At {} tables", seats.len()),
    };
    let seen = |id: &str| props.players.iter().find(|player| player.id == id);
    let query = search.trim().to_lowercase();
    let matches = |name: &str| query.is_empty() || name.to_lowercase().contains(&query);

    let on_search = {
        let search = search.clone();
        Callback::from(move |event: InputEvent| search.set(input_value(&event)))
    };
    let toggle_collapsed = {
        let collapsed = collapsed.clone();
        Callback::from(move |_: MouseEvent| collapsed.set(!*collapsed))
    };
    let tab_button = |target: SidebarTab, label: String, badge: usize| {
        let active = *tab == target;
        let tab = tab.clone();
        html! {
            <button
                type="button"
                role="tab"
                aria-selected={active.to_string()}
                aria-controls="lobby-sidebar-panel"
                class={classes!("sidebar-tab", active.then_some("active"))}
                onclick={Callback::from(move |_: MouseEvent| tab.set(target))}
            >
                {label}
                if badge > 0 {
                    <span class="sidebar-badge" aria-label={format!("{} waiting for your answer", badge)}>{badge}</span>
                }
            </button>
        }
    };

    let render_row = |row: &Row| {
        let on_select = {
            let callback = props.on_player_select.clone();
            let id = row.id.clone();
            Callback::from(move |_: MouseEvent| callback.emit(id.clone()))
        };
        html! {
            <li class={classes!("player-row", row.lit.then_some("seated"))} key={row.id.clone()}>
                <button type="button" class="player-row-main" onclick={on_select}
                    title="Show what is known about this player">
                    <span class={classes!("player-avatar", row.online.then_some("online"))} aria-hidden="true">{initial(&row.name)}</span>
                    <span class="player-row-text">
                        <span class="player-row-name">
                            {&row.name}
                            if row.relation == Relation::Me { <span class="player-row-you">{" (you)"}</span> }
                        </span>
                        <span class="player-row-detail">{&row.detail}</span>
                    </span>
                </button>
                <FriendControls
                    user_id={row.id.clone()}
                    username={row.name.clone()}
                    relation={row.relation.clone()}
                    busy={social.is_busy(&row.id)}
                    compact=true
                    on_action={props.on_action.clone()}
                />
            </li>
        }
    };
    let render_list = |rows: &[Row]| html! {
        <ul class="player-list">{ for rows.iter().map(render_row) }</ul>
    };

    let friends_label = if server_friends {
        format!("Friends ({})", social.friends.len())
    } else if social.server == Some(false) {
        format!("Favourites ({})", social.favourites.len())
    } else {
        "Friends".to_string()
    };

    let panel = match *tab {
        SidebarTab::AtTables => {
            let rows: Vec<Row> = props
                .players
                .iter()
                .filter(|player| matches(&player.username))
                .map(|player| Row {
                    id: player.id.clone(),
                    name: player.username.clone(),
                    detail: seat_detail(player),
                    lit: true,
                    online: false,
                    relation: social.relation(&player.id, &props.my_id),
                })
                .collect();
            if !rows.is_empty() {
                render_list(&rows)
            } else if !query.is_empty() && !props.players.is_empty() {
                html! { <div class="sidebar-empty"><p>{format!("No player here matches \"{}\".", search.trim())}</p></div> }
            } else if !props.loaded {
                html! { <div class="sidebar-empty"><p>{"Loading players…"}</p></div> }
            } else {
                html! {
                    <div class="sidebar-empty">
                        <p>{"Nobody is seated right now."}</p>
                        <p class="sidebar-hint">{"Players appear here when they sit down at a table."}</p>
                    </div>
                }
            }
        }
        SidebarTab::Friends if social.server.is_none() => html! {
            <div class="sidebar-empty"><p>{"Loading friends…"}</p></div>
        },
        SidebarTab::Friends if server_friends => {
            let friend_detail = |id: &str, online: bool| match seen(id) {
                Some(player) => seat_detail(player),
                None if online => "Online".to_string(),
                None => "Offline, not at a table shown here".to_string(),
            };
            let incoming: Vec<Row> = social
                .incoming
                .iter()
                .filter(|request| matches(&request.display_name))
                .map(|request| Row {
                    id: request.user_id.clone(),
                    name: request.display_name.clone(),
                    detail: "Wants to be friends".to_string(),
                    lit: false,
                    online: request.is_online,
                    relation: Relation::Incoming { friendship_id: request.friendship_id },
                })
                .collect();
            let friends: Vec<Row> = social
                .friends
                .iter()
                .filter(|friend| matches(&friend.display_name))
                .map(|friend| Row {
                    id: friend.user_id.clone(),
                    name: friend.display_name.clone(),
                    detail: friend_detail(&friend.user_id, friend.is_online),
                    lit: friend.is_online || seen(&friend.user_id).is_some(),
                    online: friend.is_online,
                    relation: Relation::Friend { friendship_id: friend.friendship_id, is_online: friend.is_online },
                })
                .collect();
            let sent: Vec<Row> = social
                .sent
                .iter()
                .filter(|request| matches(&request.username))
                .map(|request| Row {
                    id: request.user_id.clone(),
                    name: request.username.clone(),
                    detail: "Waiting for their answer".to_string(),
                    lit: false,
                    online: false,
                    relation: Relation::Sent,
                })
                .collect();
            if incoming.is_empty() && friends.is_empty() && sent.is_empty() {
                if !query.is_empty() {
                    html! { <div class="sidebar-empty"><p>{format!("No friend matches \"{}\".", search.trim())}</p></div> }
                } else {
                    html! {
                        <div class="sidebar-empty">
                            <p>{"No friends yet."}</p>
                            <p class="sidebar-hint">{"Send a friend request to a player you meet at a table."}</p>
                        </div>
                    }
                }
            } else {
                html! {
                    <>
                        if !incoming.is_empty() {
                            <h4 class="sidebar-section">{format!("Requests for you ({})", incoming.len())}</h4>
                            { render_list(&incoming) }
                        }
                        if !friends.is_empty() {
                            if !incoming.is_empty() || !sent.is_empty() {
                                <h4 class="sidebar-section">{format!("Friends ({})", friends.len())}</h4>
                            }
                            { render_list(&friends) }
                        }
                        if !sent.is_empty() {
                            <h4 class="sidebar-section">{format!("Sent from this browser ({})", sent.len())}</h4>
                            { render_list(&sent) }
                        }
                    </>
                }
            }
        }
        SidebarTab::Friends => {
            let rows: Vec<Row> = social
                .favourites
                .iter()
                .map(|favourite| {
                    let player = seen(&favourite.id);
                    Row {
                        id: favourite.id.clone(),
                        name: player.map(|p| p.username.clone()).unwrap_or_else(|| favourite.username.clone()),
                        detail: player.map(seat_detail).unwrap_or_else(|| "Not at any of your tables".to_string()),
                        lit: player.is_some(),
                        online: false,
                        relation: Relation::Favourite,
                    }
                })
                .filter(|row| matches(&row.name))
                .collect();
            if rows.is_empty() {
                html! {
                    <div class="sidebar-empty">
                        <p>{ if query.is_empty() { "No favourites yet." } else { "No favourite matches." } }</p>
                        <p class="sidebar-hint">{"Star a player you meet at a table to keep them here."}</p>
                    </div>
                }
            } else {
                render_list(&rows)
            }
        }
    };

    let footnote = match (*tab, social.server) {
        (SidebarTab::AtTables, _) if props.public_listing => {
            "Players at the tables you have visited and at the busiest public tables. The server has no player search."
        }
        (SidebarTab::AtTables, _) => {
            "Built from the tables in your list. This server has no public table list or player directory."
        }
        (SidebarTab::Friends, Some(false)) => {
            "This server has no friends list. Favourites are saved in this browser only and nobody is notified."
        }
        (SidebarTab::Friends, _) => {
            "Friends and requests come from the server. It lists only the requests you receive, so the ones you send are remembered in this browser."
        }
    };
    let list_size = match *tab {
        SidebarTab::AtTables => props.players.len(),
        SidebarTab::Friends => social.friends.len() + social.incoming.len() + social.sent.len() + social.favourites.len(),
    };

    html! {
        <aside class={classes!("player-sidebar", collapsed.then_some("collapsed"))} aria-label="Players">
            <div class="sidebar-header">
                <h3>{"Players"}</h3>
                <button
                    type="button"
                    class="sidebar-collapse"
                    aria-expanded={(!*collapsed).to_string()}
                    aria-controls="lobby-sidebar-body"
                    onclick={toggle_collapsed}
                >
                    { if *collapsed { format!("Show ({})", others) } else { "Hide".to_string() } }
                </button>
            </div>

            if !*collapsed {
                <div class="sidebar-body" id="lobby-sidebar-body">
                    <div class="sidebar-tabs" role="tablist" aria-label="Player lists">
                        { tab_button(SidebarTab::AtTables, format!("At tables ({})", others), 0) }
                        { tab_button(SidebarTab::Friends, friends_label, if server_friends { social.incoming.len() } else { 0 }) }
                    </div>

                    if list_size > 4 || !search.is_empty() {
                        <input
                            type="search"
                            class="lobby-input sidebar-search"
                            placeholder="Filter by name"
                            aria-label="Filter players by name"
                            value={(*search).clone()}
                            oninput={on_search}
                        />
                    }

                    <div class="sidebar-panel" id="lobby-sidebar-panel" role="tabpanel">{panel}</div>

                    <p class="sidebar-footnote">{footnote}</p>
                </div>
            }
        </aside>
    }
}
