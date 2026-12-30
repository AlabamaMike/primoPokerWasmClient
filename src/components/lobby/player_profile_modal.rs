use yew::prelude::*;
use yew_router::prelude::*;

use crate::types::AppRoute;

use super::controls::{focus_node, focused_element, input_value};
use super::friend_button::FriendControls;
use super::lobby_data::{
    self, format_chips, initial, PlayerSeat, PlayerStatistics, ProfileInfo, Relation, SocialAction,
    SupportQuery, NOTE_MAX_CHARS,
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
    /// The server keeps a block list, so blocking can be offered.
    #[prop_or_default]
    pub can_block: bool,
    pub on_close: Callback<()>,
    pub on_action: Callback<SocialAction>,
    pub on_go_to_table: Callback<String>,
    /// Invite this friend to a table: `(id, name)`.
    #[prop_or_default]
    pub on_invite: Callback<(String, String)>,
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Ready(ProfileInfo, PlayerStatistics),
}

/// The private note about the player, as last read from or saved to the server.
#[derive(Clone, PartialEq)]
enum NoteState {
    Loading,
    /// The server has no notes (or could not be asked): the section is hidden.
    Unavailable,
    Ready { saved: String, saving: bool, message: Option<(bool, String)> },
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
                    // Statistics are shared for public profiles and for yourself.
                    let statistics = if is_me || matches!(info, ProfileInfo::Public { .. }) {
                        lobby_data::fetch_statistics(&id).await
                    } else {
                        PlayerStatistics::Unavailable
                    };
                    profile.set(Loaded::Ready(info, statistics));
                });
            } else {
                profile.set(Loaded::Ready(ProfileInfo::Unavailable, PlayerStatistics::Unavailable));
            }
        });
    }

    // The badges the player features on a public profile: the ids come with
    // the profile itself and are joined to the public catalog, which the app
    // reads once, so a profile costs no request of its own for them.
    let badges = use_state(Vec::<crate::services::progression_service::Achievement>::new);
    {
        let badges = badges.clone();
        let ids = match &*profile {
            Loaded::Ready(ProfileInfo::Public { featured_badge_ids, .. }, _) => featured_badge_ids.clone(),
            _ => Vec::new(),
        };
        use_effect_with((player.id.clone(), ids), move |(_, ids)| {
            badges.set(Vec::new());
            if !ids.is_empty() {
                let ids = ids.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // Without the catalog the badges are left out, silently.
                    if let Ok(catalog) = crate::services::progression_service::catalog().await {
                        badges.set(catalog.pick(&ids));
                    }
                });
            }
        });
    }

    // The private note about this player.
    let note = use_state(|| NoteState::Loading);
    let draft = use_state(String::new);
    {
        let note = note.clone();
        let draft = draft.clone();
        let wanted = props.profiles_available && !is_me;
        use_effect_with(player.id.clone(), move |id| {
            if wanted {
                let id = id.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    match lobby_data::fetch_note(&id).await {
                        Ok(saved) => {
                            let saved = saved.unwrap_or_default();
                            draft.set(saved.clone());
                            note.set(NoteState::Ready { saved, saving: false, message: None });
                        }
                        Err(_) => note.set(NoteState::Unavailable),
                    }
                });
            } else {
                note.set(NoteState::Unavailable);
            }
        });
    }
    let note_input = use_node_ref();
    let save_note = {
        let note_input = note_input.clone();
        let note = note.clone();
        let draft = draft.clone();
        let id = player.id.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let NoteState::Ready { saved, saving: false, .. } = (*note).clone() else {
                return;
            };
            let text = draft.trim().to_string();
            note.set(NoteState::Ready { saved: saved.clone(), saving: true, message: None });
            let (note, draft, id) = (note.clone(), draft.clone(), id.clone());
            let note_input = note_input.clone();
            wasm_bindgen_futures::spawn_local(async move {
                // The Save button is about to be disabled; a disabled button
                // swallows key presses, so focus goes back to the note.
                let refocus = move || {
                    gloo_timers::callback::Timeout::new(0, move || focus_node(&note_input)).forget();
                };
                match lobby_data::save_note(&id, &text).await {
                    Ok(()) => {
                        draft.set(text.clone());
                        let message = if text.is_empty() { "Note deleted." } else { "Note saved." };
                        note.set(NoteState::Ready {
                            saved: text,
                            saving: false,
                            message: Some((true, message.to_string())),
                        });
                        refocus();
                    }
                    Err(error) => note.set(NoteState::Ready {
                        saved,
                        saving: false,
                        message: Some((false, format!("Could not save the note: {}", error))),
                    }),
                }
            });
        })
    };
    let on_note_input = {
        let draft = draft.clone();
        Callback::from(move |event: InputEvent| draft.set(input_value(&event)))
    };

    // Blocking asks for a second click.
    let confirm_block = use_state(|| false);
    let on_block = {
        let confirm_block = confirm_block.clone();
        let callback = props.on_action.clone();
        let (user_id, username) = (player.id.clone(), player.username.clone());
        Callback::from(move |_: MouseEvent| {
            if *confirm_block {
                confirm_block.set(false);
                callback.emit(SocialAction::Block { user_id: user_id.clone(), username: username.clone() });
            } else {
                confirm_block.set(true);
            }
        })
    };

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

    // What the player wears comes with the public profile this dialog reads
    // anyway: no request of its own, and nothing for a private profile.
    let worn = match &*profile {
        Loaded::Ready(ProfileInfo::Public { equipped, .. }, _) => equipped.clone(),
        _ => Default::default(),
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
        Relation::Friend { .. } => Some("Friend · offline"),
        Relation::Incoming { .. } => Some("Wants to be friends with you"),
        Relation::Sent { .. } => Some("Friend request sent"),
        Relation::Blocked => Some("Blocked by you"),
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
                        <crate::components::cosmetics::FramedAvatar frame={worn.frame.clone()} class="profile-framed">
                            <span class="player-avatar large" aria-hidden="true">{initial(&title)}</span>
                        </crate::components::cosmetics::FramedAvatar>
                        <div>
                            <h3 id="player-profile-title">
                                {&title}
                                if is_me { <span class="player-row-you">{" (you)"}</span> }
                            </h3>
                            if worn.title.is_some() {
                                <p class="profile-sub profile-worn-title">
                                    <crate::components::cosmetics::TitleText title={worn.title.clone()} />
                                </p>
                            }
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
                                    if !badges.is_empty() {
                                        <div class="profile-badges">
                                            <h4 class="profile-heading">{"Featured badges"}</h4>
                                            <crate::components::progression::BadgeRow badges={(*badges).clone()} />
                                            <p class="profile-badges-note">{"Badges are earned by playing and are for show only."}</p>
                                        </div>
                                    }
                                    <h4 class="profile-heading">{"About"}</h4>
                                    if bio.is_empty() {
                                        <p class="profile-state">{"This player has not written a bio."}</p>
                                    } else {
                                        <p class="profile-bio">{bio}</p>
                                    }
                                    { statistics_view(statistics) }
                                </>
                            },
                            Loaded::Ready(ProfileInfo::Private, statistics) => html! {
                                <>
                                    <p class="profile-state private">
                                        <strong>{"Private profile. "}</strong>
                                        { if is_me {
                                            "Other players cannot see your bio or statistics. You can make your profile public on the Profile page."
                                        } else {
                                            "This player has not made a profile public, so their bio and statistics are not shown."
                                        } }
                                    </p>
                                    if is_me { { statistics_view(statistics) } }
                                </>
                            },
                            Loaded::Ready(ProfileInfo::Unavailable, _) if props.profiles_available => html! {
                                <p class="profile-state">{"The profile could not be loaded."}</p>
                            },
                            Loaded::Ready(ProfileInfo::Unavailable, _) => html! {
                                <p class="profile-state">{"This server keeps no player profiles or statistics; only the seats below are known."}</p>
                            },
                        } }
                    </section>

                    if let NoteState::Ready { saved, saving, message } = &*note {
                        <form class="profile-note-form" onsubmit={save_note}>
                            <label class="profile-heading" for="player-note">{"Your private note"}</label>
                            <textarea
                                ref={note_input}
                                id="player-note"
                                class="lobby-input profile-note-input"
                                rows="3"
                                maxlength={NOTE_MAX_CHARS.to_string()}
                                placeholder="Only you can see this. How do they play?"
                                value={(*draft).clone()}
                                disabled={*saving}
                                oninput={on_note_input}
                            />
                            <div class="profile-note-actions">
                                <span class={classes!("profile-note-status", message.as_ref().map(|(ok, _)| if *ok { "ok" } else { "error" }))} role="status">
                                    { match message {
                                        Some((_, text)) if draft.trim() == saved.trim() || text.starts_with("Could not") => text.clone(),
                                        _ => format!("{}/{}", draft.chars().count(), NOTE_MAX_CHARS),
                                    } }
                                </span>
                                <button type="submit" class="lobby-btn secondary small note-save"
                                    disabled={*saving || draft.trim() == saved.trim()}>
                                    { if *saving { "Saving…" } else if draft.trim().is_empty() && !saved.is_empty() { "Delete note" } else { "Save note" } }
                                </button>
                            </div>
                        </form>
                    }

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
                    if !matches!(player.relation, Relation::Me | Relation::Blocked) {
                        <super::club_invite::ClubInvite player_id={player.id.clone()} username={player.username.clone()} />
                    }
                </div>

                <footer class="lobby-dialog-foot">
                    if props.can_block && !matches!(player.relation, Relation::Me | Relation::Blocked | Relation::Unknown) {
                        <button type="button" class={classes!("lobby-btn", "ghost", "friend-block", confirm_block.then_some("danger"))}
                            disabled={player.busy} onclick={on_block}
                            title="They will not be able to send you friend requests or find you in player search">
                            { if *confirm_block { "Confirm block" } else { "Block" } }
                        </button>
                    }
                    if !matches!(player.relation, Relation::Me) {
                        <Link<AppRoute, SupportQuery>
                            to={AppRoute::SupportNew}
                            query={Some(SupportQuery::report(&player.id, &player.username))}
                            classes="lobby-btn ghost report-player">
                            {"Report player"}
                        </Link<AppRoute, SupportQuery>>
                    }
                    if matches!(player.relation, Relation::Friend { .. }) {
                        <button type="button" class="lobby-btn secondary friend-invite"
                            onclick={{
                                let callback = props.on_invite.clone();
                                let friend = (player.id.clone(), player.username.clone());
                                Callback::from(move |_: MouseEvent| callback.emit(friend.clone()))
                            }}>
                            {"Invite to a table"}
                        </button>
                    }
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

/// The statistics block of the profile section.
fn statistics_view(statistics: &PlayerStatistics) -> Html {
    match statistics {
        PlayerStatistics::Unavailable => html! {},
        PlayerStatistics::NoHands => html! {
            <>
                <h4 class="profile-heading">{"Statistics"}</h4>
                <p class="profile-state">{"No hands recorded yet."}</p>
            </>
        },
        PlayerStatistics::Recorded(stats) => html! {
            <>
                <h4 class="profile-heading">{"Statistics (all time)"}</h4>
                <dl class="profile-stats">
                    { for stats.iter().map(|(label, value)| html! {
                        <div class="profile-stat"><dt>{label}</dt><dd>{value}</dd></div>
                    }) }
                </dl>
            </>
        },
    }
}
