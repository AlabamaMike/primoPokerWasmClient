// "Invite to a club" in a player's profile: for someone who moderates at
// least one club (moderator, manager or owner), invite the player to one of
// them (`POST /api/clubs/{id}/invite`). The invitation lands in the player's
// inbox; they join by accepting it. Nothing is shown to anyone else.
use yew::prelude::*;

use super::controls::LobbySelect;
use crate::services::club_service::{self, ClubAction, ClubSummary};

#[derive(Properties, PartialEq)]
pub struct ClubInviteProps {
    pub player_id: String,
    pub username: String,
}

/// The clubs the signed-in player may invite people to.
pub fn inviting_clubs(clubs: Vec<ClubSummary>) -> Vec<ClubSummary> {
    clubs
        .into_iter()
        .filter(|club| club.is_active() && !club.is_suspended() && club.role.can_moderate())
        .collect()
}

#[function_component(ClubInvite)]
pub fn club_invite(props: &ClubInviteProps) -> Html {
    let clubs = use_state(Vec::<ClubSummary>::new);
    let open = use_state(|| false);
    let chosen = use_state(String::new);
    let busy = use_state(|| false);
    // (is an error, text)
    let result = use_state(|| None::<(bool, String)>);
    {
        let (clubs, chosen) = (clubs.clone(), chosen.clone());
        use_effect_with(props.player_id.clone(), move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                // A server without clubs, or a failed read: the control stays hidden.
                if let Ok(mine) = club_service::my_clubs().await {
                    let mine = inviting_clubs(mine);
                    if let Some(first) = mine.first() {
                        chosen.set(first.id.clone());
                    }
                    clubs.set(mine);
                }
            });
        });
    }
    if clubs.is_empty() {
        return html! {};
    }
    let toggle = {
        let (open, result) = (open.clone(), result.clone());
        Callback::from(move |_: MouseEvent| {
            result.set(None);
            open.set(!*open);
        })
    };
    let send = {
        let (clubs, chosen, busy, result) = (clubs.clone(), chosen.clone(), busy.clone(), result.clone());
        let (player_id, username) = (props.player_id.clone(), props.username.clone());
        Callback::from(move |_: MouseEvent| {
            let Some(club) = clubs.iter().find(|club| club.id == *chosen).cloned() else {
                return;
            };
            busy.set(true);
            result.set(None);
            let (busy, result) = (busy.clone(), result.clone());
            let (player_id, username) = (player_id.clone(), username.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let outcome = club_service::act(&club.id, &ClubAction::Invite(player_id)).await;
                busy.set(false);
                result.set(Some(match outcome {
                    Ok(_) => (false, format!("{} has been invited to {}. They join by accepting the invitation in their inbox.", username, club.name)),
                    Err(error) if club_service::is_conflict(&error) => (
                        true,
                        format!("{} is already a member of {}, already invited, or cannot be invited there.", username, club.name),
                    ),
                    Err(error) => (true, club_service::failure_text(&error)),
                }));
            });
        })
    };
    let options: Vec<(AttrValue, AttrValue)> = clubs.iter().map(|club| (AttrValue::from(club.id.clone()), AttrValue::from(club.name.clone()))).collect();
    html! {
        <section class="profile-section profile-club-invite" aria-label="Invite to a club">
            <button type="button" class="lobby-btn secondary small club-invite-open" aria-expanded={(*open).to_string()} onclick={toggle}>
                {"Invite to a club"}
            </button>
            if *open {
                <div class="club-invite-form">
                    if options.len() > 1 {
                        <label for="club-invite-choice">{"Club"}</label>
                        <LobbySelect id="club-invite-choice" value={(*chosen).clone()} options={options} disabled={*busy}
                            onchange={{ let chosen = chosen.clone(); Callback::from(move |id: String| chosen.set(id)) }} />
                    } else if let Some((_, name)) = options.first() {
                        <span class="club-invite-only">{format!("To {}", name)}</span>
                    }
                    <button type="button" class="lobby-btn primary small club-invite-send" disabled={*busy} onclick={send}>
                        { if *busy { "Inviting…" } else { "Send invitation" } }
                    </button>
                </div>
            }
            if let Some((is_error, text)) = &*result {
                <p class={classes!("lobby-hint", "club-invite-result", is_error.then_some("warning"))}
                    role={ if *is_error { "alert" } else { "status" } }>{text}</p>
            }
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::club_service::ClubRole;

    #[test]
    fn only_moderated_active_clubs_take_invitations() {
        let club = |id: &str, role: ClubRole, state: &str, status: &str| ClubSummary {
            id: id.to_string(),
            role,
            state: state.to_string(),
            status: status.to_string(),
            ..Default::default()
        };
        let kept = inviting_clubs(vec![
            club("member", ClubRole::Member, "active", "active"),
            club("moderator", ClubRole::Moderator, "active", "active"),
            club("owner", ClubRole::Owner, "active", "active"),
            club("invited", ClubRole::Manager, "invited", "active"),
            club("suspended", ClubRole::Owner, "active", "suspended"),
        ]);
        assert_eq!(kept.iter().map(|club| club.id.as_str()).collect::<Vec<_>>(), ["moderator", "owner"]);
    }
}
