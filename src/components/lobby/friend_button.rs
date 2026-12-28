use yew::prelude::*;

use super::lobby_data::{Relation, SocialAction};

#[derive(Properties, PartialEq)]
pub struct FriendControlsProps {
    pub user_id: String,
    pub username: String,
    pub relation: Relation,
    /// A request about this player is in flight.
    #[prop_or_default]
    pub busy: bool,
    /// Compact buttons for list rows; full-size ones for the player dialog.
    #[prop_or_default]
    pub compact: bool,
    /// Offer "Remove friend" (only the player dialog does).
    #[prop_or_default]
    pub allow_remove: bool,
    pub on_action: Callback<SocialAction>,
}

/// The friend action(s) that apply to a player, given how they relate to the
/// signed-in player: add, accept/decline, remove, or (on a backend without a
/// friends API) the browser-only favourite toggle.
#[function_component(FriendControls)]
pub fn friend_controls(props: &FriendControlsProps) -> Html {
    let size = props.compact.then_some("small");
    let emit = |action: SocialAction| {
        let callback = props.on_action.clone();
        Callback::from(move |_: MouseEvent| callback.emit(action.clone()))
    };
    let user_id = props.user_id.clone();
    let username = props.username.clone();
    let busy = props.busy;

    match &props.relation {
        Relation::Me | Relation::Unknown => html! {},
        Relation::Blocked => {
            if props.allow_remove {
                html! {
                    <button type="button" class={classes!("lobby-btn", "secondary", size, "friend-unblock")} disabled={busy}
                        onclick={emit(SocialAction::Unblock { user_id, username })}>
                        { if busy { "Unblocking…" } else { "Unblock" } }
                    </button>
                }
            } else {
                html! { <span class="friend-state is-blocked">{"Blocked"}</span> }
            }
        }
        Relation::Stranger => html! {
            <button type="button" class={classes!("lobby-btn", "secondary", size, "friend-add")} disabled={busy}
                aria-label={format!("Send {} a friend request", username)}
                onclick={emit(SocialAction::SendRequest { user_id, username })}>
                { if busy { "Sending…" } else if props.compact { "Add friend" } else { "Send friend request" } }
            </button>
        },
        Relation::Sent { friendship_id: Some(friendship_id) } => html! {
            <button type="button" class={classes!("lobby-btn", "ghost", size, "friend-withdraw")} disabled={busy}
                aria-label={format!("Withdraw your friend request to {}", username)}
                onclick={emit(SocialAction::Withdraw { friendship_id: *friendship_id, user_id, username })}>
                { if busy { "Withdrawing…" } else if props.compact { "Withdraw" } else { "Withdraw request" } }
            </button>
        },
        Relation::Sent { friendship_id: None } => html! {
            <span class="friend-state">{"Request sent"}</span>
        },
        Relation::Incoming { friendship_id } => html! {
            <span class="friend-actions">
                <button type="button" class={classes!("lobby-btn", "primary", size, "friend-accept")} disabled={busy}
                    aria-label={format!("Accept {}'s friend request", username)}
                    onclick={emit(SocialAction::Accept { friendship_id: *friendship_id, user_id: user_id.clone(), username: username.clone() })}>
                    {"Accept"}
                </button>
                <button type="button" class={classes!("lobby-btn", "ghost", size, "friend-decline")} disabled={busy}
                    aria-label={format!("Decline {}'s friend request", username)}
                    onclick={emit(SocialAction::Decline { friendship_id: *friendship_id, user_id, username })}>
                    {"Decline"}
                </button>
            </span>
        },
        Relation::Friend { friendship_id, .. } => {
            if props.allow_remove {
                html! {
                    <button type="button" class={classes!("lobby-btn", "ghost", size, "friend-remove")} disabled={busy}
                        onclick={emit(SocialAction::RemoveFriend { friendship_id: *friendship_id, user_id, username })}>
                        { if busy { "Removing…" } else { "Remove friend" } }
                    </button>
                }
            } else {
                html! { <span class="friend-state is-friend">{"Friend"}</span> }
            }
        }
        Relation::Favourite | Relation::NotFavourite => {
            let on = props.relation == Relation::NotFavourite;
            if props.compact {
                html! {
                    <button type="button" class={classes!("player-star", (!on).then_some("on"))}
                        aria-pressed={(!on).to_string()}
                        aria-label={ if on { format!("Add {} to favourites", username) } else { format!("Remove {} from favourites", username) } }
                        title={ if on { "Add to favourites" } else { "Remove from favourites" } }
                        onclick={emit(SocialAction::SetFavourite { user_id, username, on })}>
                        { if on { "☆" } else { "★" } }
                    </button>
                }
            } else {
                html! {
                    <button type="button" class={classes!("lobby-btn", if on { "secondary" } else { "ghost" })}
                        onclick={emit(SocialAction::SetFavourite { user_id, username, on })}>
                        { if on { "☆ Add to favourites" } else { "★ Remove from favourites" } }
                    </button>
                }
            }
        }
    }
}
