use yew::prelude::*;

use super::controls::input_value;
use super::friend_button::FriendControls;
use super::leaderboard::Leaderboard;
use super::lobby_data::{
    self, format_chips, initial, Relation, SeenPlayer, SocialAction, SocialView, SEARCH_MIN_CHARS,
};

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
    /// Bumped by the lobby to bring the friend requests into view.
    #[prop_or_default]
    pub show_requests: u32,
    pub on_player_select: Callback<String>,
    /// A player the lobby may not know by name yet: `(id, username)`.
    pub on_named_select: Callback<(String, String)>,
    pub on_action: Callback<SocialAction>,
    /// Invite a friend to a table: `(id, name)`.
    #[prop_or_default]
    pub on_invite: Callback<(String, String)>,
}

#[derive(Clone, Copy, PartialEq)]
enum SidebarTab {
    AtTables,
    Friends,
    Find,
}

/// Where a player search stands.
#[derive(Clone, PartialEq)]
enum Found {
    Idle,
    Searching,
    Results(String, Vec<(String, String, Option<String>)>),
    Failed(String),
}

/// One row: a player, where they sit, and the friend action that applies.
struct Row {
    id: String,
    /// Account name, for the profile dialog (`name` may be a display name).
    username: String,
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
    let find_text = use_state(String::new);
    let found = use_state(|| Found::Idle);
    let root = use_node_ref();
    {
        // The lobby asked for the friend requests: open that tab and scroll to it.
        let (tab, collapsed, root) = (tab.clone(), collapsed.clone(), root.clone());
        use_effect_with(props.show_requests, move |count| {
            if *count > 0 {
                tab.set(SidebarTab::Friends);
                collapsed.set(false);
                if let Some(element) = root.cast::<web_sys::Element>() {
                    element.scroll_into_view();
                }
                super::controls::focus_node(&root);
            }
        });
    }
    let on_find_input = {
        let find_text = find_text.clone();
        Callback::from(move |event: InputEvent| find_text.set(input_value(&event)))
    };
    let on_find = {
        let (find_text, found) = (find_text.clone(), found.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let query = find_text.trim().to_string();
            if query.chars().count() < SEARCH_MIN_CHARS || *found == Found::Searching {
                return;
            }
            found.set(Found::Searching);
            let found = found.clone();
            wasm_bindgen_futures::spawn_local(async move {
                found.set(match lobby_data::search_players(&query).await {
                    Ok(players) => Found::Results(query, players),
                    Err(error) => Found::Failed(error),
                });
            });
        })
    };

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
            let callback = props.on_named_select.clone();
            let named = (row.id.clone(), row.username.clone());
            Callback::from(move |_: MouseEvent| callback.emit(named.clone()))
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
                if matches!(row.relation, Relation::Friend { .. }) {
                    <button type="button" class="lobby-btn ghost small friend-invite"
                        aria-label={format!("Invite {} to a table", row.name)}
                        onclick={{
                            let callback = props.on_invite.clone();
                            let friend = (row.id.clone(), row.name.clone());
                            Callback::from(move |_: MouseEvent| callback.emit(friend.clone()))
                        }}>
                        {"Invite"}
                    </button>
                }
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
                    username: player.username.clone(),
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
                None => "Offline".to_string(),
            };
            let incoming: Vec<Row> = social
                .incoming
                .iter()
                .filter(|request| matches(&request.display_name))
                .map(|request| Row {
                    id: request.user_id.clone(),
                    username: request.username.clone(),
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
                    username: friend.username.clone(),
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
                    username: request.username.clone(),
                    name: request.username.clone(),
                    detail: "Waiting for their answer".to_string(),
                    lit: false,
                    online: false,
                    relation: Relation::Sent { friendship_id: request.friendship_id },
                })
                .collect();
            let blocked: Vec<Row> = social
                .blocked
                .iter()
                .flatten()
                .filter(|entry| matches(&entry.username))
                .map(|entry| Row {
                    id: entry.user_id.clone(),
                    username: entry.username.clone(),
                    name: entry.username.clone(),
                    detail: "Open to unblock".to_string(),
                    lit: false,
                    online: false,
                    relation: Relation::Blocked,
                })
                .collect();
            if incoming.is_empty() && friends.is_empty() && sent.is_empty() && blocked.is_empty() {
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
                            if !incoming.is_empty() || !sent.is_empty() || !blocked.is_empty() {
                                <h4 class="sidebar-section">{format!("Friends ({})", friends.len())}</h4>
                            }
                            { render_list(&friends) }
                        }
                        if !sent.is_empty() {
                            <h4 class="sidebar-section">
                                { if social.sent_from_server {
                                    format!("Sent by you ({})", sent.len())
                                } else {
                                    format!("Sent from this browser ({})", sent.len())
                                } }
                            </h4>
                            { render_list(&sent) }
                        }
                        if !blocked.is_empty() {
                            <h4 class="sidebar-section">{format!("Blocked ({})", blocked.len())}</h4>
                            { render_list(&blocked) }
                        }
                    </>
                }
            }
        }
        SidebarTab::Find => {
            let results = match &*found {
                Found::Idle => html! {
                    <div class="sidebar-empty">
                        <p class="sidebar-hint">{"Search by username or public display name."}</p>
                    </div>
                },
                Found::Searching => html! { <div class="sidebar-empty"><p role="status">{"Searching…"}</p></div> },
                Found::Failed(error) => html! {
                    <div class="sidebar-empty"><p role="alert">{format!("The search failed: {}", error)}</p></div>
                },
                Found::Results(query, players) if players.is_empty() => html! {
                    <div class="sidebar-empty">
                        <p role="status">{format!("No player's username or display name contains \"{}\".", query)}</p>
                        <p class="sidebar-hint">{"You are left out of your own search, and so is anyone blocked."}</p>
                    </div>
                },
                Found::Results(_, players) => {
                    let rows: Vec<Row> = players
                        .iter()
                        .map(|(id, username, display_name)| Row {
                            id: id.clone(),
                            username: username.clone(),
                            name: display_name.clone().unwrap_or_else(|| username.clone()),
                            detail: match (seen(id).map(seat_detail), display_name) {
                                (Some(seat), Some(_)) => format!("{} · {}", username, seat),
                                (Some(seat), None) => seat,
                                (None, Some(_)) => username.clone(),
                                (None, None) => "Not at a table shown here".to_string(),
                            },
                            lit: seen(id).is_some(),
                            online: false,
                            relation: social.relation(id, &props.my_id),
                        })
                        .collect();
                    html! {
                        <>
                            <h4 class="sidebar-section" role="status">{format!("{} found", rows.len())}</h4>
                            { render_list(&rows) }
                        </>
                    }
                }
            };
            let too_short = find_text.trim().chars().count() < SEARCH_MIN_CHARS;
            html! {
                <>
                    <form class="sidebar-find" role="search" onsubmit={on_find}>
                        <input
                            type="search"
                            class="lobby-input sidebar-find-input"
                            placeholder="Username or display name"
                            aria-label="Find a player by username or display name"
                            maxlength="40"
                            value={(*find_text).clone()}
                            oninput={on_find_input}
                        />
                        <button type="submit" class="lobby-btn secondary small sidebar-find-btn"
                            disabled={too_short || *found == Found::Searching}>
                            {"Search"}
                        </button>
                    </form>
                    {results}
                </>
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
                        username: favourite.username.clone(),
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
        (SidebarTab::Friends, _) if social.sent_from_server => {
            "Friends, requests and who is online update live. Online means signed in with the app open, at a table or not."
        }
        (SidebarTab::Friends, _) => {
            "Friends and requests come from the server. It lists only the requests you receive, so the ones you send are remembered in this browser."
        }
        (SidebarTab::Find, _) => "Search covers every registered player. Open a result to see their profile.",
    };
    let list_size = match *tab {
        SidebarTab::AtTables => props.players.len(),
        SidebarTab::Friends => social.friends.len() + social.incoming.len() + social.sent.len() + social.favourites.len(),
        SidebarTab::Find => 0,
    };

    html! {
        <aside ref={root} tabindex="-1" class={classes!("player-sidebar", collapsed.then_some("collapsed"))} aria-label="Players">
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
                        if server_friends {
                            { tab_button(SidebarTab::Find, "Find".to_string(), 0) }
                        }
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
            if server_friends {
                <Leaderboard my_id={props.my_id.clone()} on_select={props.on_named_select.clone()} />
            }
        </aside>
    }
}
