use yew::prelude::*;

use super::controls::{focus_node, focused_element};
use super::friend_button::FriendControls;
use super::lobby_data::{
    self, format_chips, initial, PlayerSeat, ProfileInfo, Relation, SocialAction,
};

/// What the lobby knows about a player before asking the server for their
/// profile: their name, how they relate to us and where they are seated.
#[derive(Clone, PartialEq)]
pub struct PlayerProfile {
    pub id: String,
    pub username: String,
    pub seats: Vec<PlayerSeat>,
    pub relation: Relation,
    /// A friend action about this player is in flight.
    pub busy: bool,
}

#[derive(Properties, PartialEq)]
pub struct PlayerProfileModalProps {
    pub player: PlayerProfile,
    /// The server has profiles (`/api/profiles/:id`); the old backend does not.
    pub profiles_available: bool,
    pub on_close: Callback<()>,
    pub on_action: Callback<SocialAction>,
    pub on_go_to_table: Callback<String>,
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Ready(ProfileInfo, Vec<(String, String)>),
}

#[function_component(PlayerProfileModal)]
pub fn player_profile_modal(props: &PlayerProfileModalProps) -> Html {
    let player = &props.player;
    let is_me = player.relation == Relation::Me;
    let dialog = use_node_ref();
    let profile = use_state(|| Loaded::Loading);
    {
        // Move focus into the dialog when it opens, and ask for the profile.
        let dialog = dialog.clone();
        let profile = profile.clone();
        let available = props.profiles_available;
        use_effect_with(player.id.clone(), move |id| {
            focus_node(&dialog);
            if available {
                let id = id.clone();
                profile.set(Loaded::Loading);
                wasm_bindgen_futures::spawn_local(async move {
                    let info = lobby_data::fetch_profile(&id).await;
                    // Statistics are only shared for public profiles.
                    let statistics = if matches!(info, ProfileInfo::Public { .. }) {
                        lobby_data::fetch_statistics(&id).await
                    } else {
                        Vec::new()
                    };
                    profile.set(Loaded::Ready(info, statistics));
                });
            } else {
                profile.set(Loaded::Ready(ProfileInfo::Unavailable, Vec::new()));
            }
        });
    }

    {
        // A friend action swaps the button that had focus for another one;
        // bring focus back into the dialog so Escape and Tab keep working.
        let dialog = dialog.clone();
        use_effect_with((player.relation.clone(), player.busy), move |_| {
            let inside = match (dialog.cast::<web_sys::Node>(), focused_element()) {
                (Some(node), Some(focused)) => node.contains(Some(&focused)),
                _ => false,
            };
            if !inside {
                focus_node(&dialog);
            }
        });
    }

    let close = {
        let callback = props.on_close.clone();
        Callback::from(move |_: MouseEvent| callback.emit(()))
    };
    // Keep Tab inside the dialog: the sentinels at either end hand focus back.
    let first = use_node_ref();
    let last = use_node_ref();
    let wrap_to = |target: &NodeRef| {
        let target = target.clone();
        Callback::from(move |_: FocusEvent| focus_node(&target))
    };
    let on_keydown = {
        let callback = props.on_close.clone();
        Callback::from(move |event: KeyboardEvent| {
            if event.key() == "Escape" {
                callback.emit(());
            }
        })
    };

    let public_name = match &*profile {
        Loaded::Ready(ProfileInfo::Public { display_name, .. }, _)
            if !display_name.trim().is_empty() && *display_name != player.username =>
        {
            Some(display_name.clone())
        }
        _ => None,
    };
    let title = public_name.clone().unwrap_or_else(|| player.username.clone());
    let relation_line = match &player.relation {
        Relation::Friend { is_online: true, .. } => Some("Friend · online"),
        Relation::Friend { .. } if player.seats.is_empty() => Some("Friend · offline"),
        Relation::Friend { .. } => Some("Friend"),
        Relation::Incoming { .. } => Some("Wants to be friends with you"),
        Relation::Sent => Some("Friend request sent"),
        Relation::Favourite => Some("In your favourites (this browser only)"),
        _ => None,
    };
    let seats_line = match player.seats.len() {
        0 => "Not seated at a table the lobby can see".to_string(),
        1 => "Seated at 1 table".to_string(),
        n => format!("Seated at {} tables", n),
    };

    html! {
        <div class="lobby-overlay" onclick={close.clone()} onkeydown={on_keydown}>
            <div
                ref={dialog}
                class="lobby-dialog player-profile"
                role="dialog"
                aria-modal="true"
                aria-labelledby="player-profile-title"
                tabindex="-1"
                onclick={|event: MouseEvent| event.stop_propagation()}
            >
                <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&last)}></span>
                <header class="lobby-dialog-head">
                    <div class="profile-identity">
                        <span class="player-avatar large" aria-hidden="true">{initial(&title)}</span>
                        <div>
                            <h3 id="player-profile-title">
                                {&title}
                                if is_me { <span class="player-row-you">{" (you)"}</span> }
                            </h3>
                            if public_name.is_some() {
                                <p class="profile-sub">{format!("@{}", player.username)}</p>
                            }
                            <p class="profile-sub">
                                if let Some(line) = relation_line { {line}{" · "} }
                                {seats_line}
                            </p>
                        </div>
                    </div>
                    <button ref={first.clone()} type="button" class="lobby-dialog-close" aria-label="Close" onclick={close.clone()}>{"×"}</button>
                </header>

                <div class="lobby-dialog-body">
                    <section class="profile-section" aria-label="Profile">
                        { match &*profile {
                            Loaded::Loading => html! { <p class="profile-state" role="status">{"Loading profile…"}</p> },
                            Loaded::Ready(ProfileInfo::Public { bio, .. }, statistics) => html! {
                                <>
                                    <h4 class="profile-heading">{"About"}</h4>
                                    if bio.is_empty() {
                                        <p class="profile-state">{"This player has not written a bio."}</p>
                                    } else {
                                        <p class="profile-bio">{bio}</p>
                                    }
                                    if !statistics.is_empty() {
                                        <h4 class="profile-heading">{"Statistics"}</h4>
                                        <dl class="profile-stats">
                                            { for statistics.iter().map(|(label, value)| html! {
                                                <div class="profile-stat"><dt>{label}</dt><dd>{value}</dd></div>
                                            }) }
                                        </dl>
                                    }
                                </>
                            },
                            Loaded::Ready(ProfileInfo::Private, _) => html! {
                                <p class="profile-state private">
                                    <strong>{"Private profile. "}</strong>
                                    { if is_me {
                                        "Other players cannot see your bio. You can make your profile public on the Profile page."
                                    } else {
                                        "This player has not made a profile public, so their bio and statistics are not shown."
                                    } }
                                </p>
                            },
                            Loaded::Ready(ProfileInfo::Unavailable, _) if props.profiles_available => html! {
                                <p class="profile-state">{"The profile could not be loaded."}</p>
                            },
                            Loaded::Ready(ProfileInfo::Unavailable, _) => html! {
                                <p class="profile-state">{"This server keeps no player profiles or statistics; only the seats below are known."}</p>
                            },
                        } }
                    </section>

                    <h4 class="profile-heading">{"At the tables"}</h4>
                    if player.seats.is_empty() {
                        <p class="profile-state">{"Not at any table the lobby has looked at."}</p>
                    } else {
                        <ul class="profile-seats">
                            { for player.seats.iter().map(|seat| {
                                let go = {
                                    let callback = props.on_go_to_table.clone();
                                    let id = seat.table_id.clone();
                                    Callback::from(move |_: MouseEvent| callback.emit(id.clone()))
                                };
                                html! {
                                    <li class="profile-seat">
                                        <div class="profile-seat-info">
                                            <span class="profile-seat-table">{&seat.table_name}</span>
                                            <span class="profile-seat-detail">
                                                {format!("Seat {} · blinds {}", seat.seat + 1, seat.stakes)}
                                            </span>
                                        </div>
                                        <div class="profile-seat-chips">
                                            <span class="profile-chips-value">{format_chips(seat.chips)}</span>
                                            <span class="profile-chips-label">{"chips at table"}</span>
                                        </div>
                                        <button type="button" class="lobby-btn ghost small" onclick={go}>
                                            {"Open table"}
                                        </button>
                                    </li>
                                }
                            }) }
                        </ul>
                    }
                </div>

                <footer class="lobby-dialog-foot">
                    <FriendControls
                        user_id={player.id.clone()}
                        username={player.username.clone()}
                        relation={player.relation.clone()}
                        busy={player.busy}
                        allow_remove=true
                        on_action={props.on_action.clone()}
                    />
                    <button ref={last.clone()} type="button" class="lobby-btn primary" onclick={close}>{"Close"}</button>
                </footer>
                <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&first)}></span>
            </div>
        </div>
    }
}
