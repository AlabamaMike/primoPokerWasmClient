//! "Invite a friend to a table": a small dialog that sends table invitations
//! (`POST /api/notifications/invite`). It works two ways round: pick friends
//! for one table (`InviteFriendsDialog`, also used by the table page), or pick
//! a table for one friend (`InviteToTableDialog`, from the friends panel).

use std::collections::HashMap;

use yew::prelude::*;

use super::controls::{focus_node, focused_element};
use super::lobby_data::{self, initial, Friend};

/// One table a friend can be invited to.
#[derive(Debug, Clone, PartialEq)]
pub struct InviteTable {
    pub id: String,
    pub name: String,
    /// Stakes and seats, e.g. "10/20 · 3/6 seated".
    pub detail: String,
    /// The signed-in player sits here.
    pub seated: bool,
}

#[derive(Clone, PartialEq)]
enum Sent {
    Sending,
    Done,
    Failed(String),
}

/// A thing to click: one (table, friend) pair.
#[derive(Clone, PartialEq)]
struct Choice {
    table_id: String,
    player_id: String,
    label: String,
    detail: String,
    /// Shown lit, like an online friend.
    lit: bool,
    /// What the button's accessible name says is being done.
    action: String,
}

#[derive(Properties, PartialEq)]
struct InviteDialogProps {
    title: String,
    intro: String,
    /// `None` while the choices load.
    choices: Option<Vec<Choice>>,
    empty: String,
    #[prop_or_default]
    load_error: Option<String>,
    on_close: Callback<()>,
}

#[function_component(InviteDialog)]
fn invite_dialog(props: &InviteDialogProps) -> Html {
    let sent = use_state(HashMap::<String, Sent>::new);
    let dialog = use_node_ref();
    let first = use_node_ref();
    let last = use_node_ref();
    {
        // On opening, and whenever the focused button is replaced by a
        // status (so Escape and Tab keep working), focus the dialog.
        let dialog = dialog.clone();
        use_effect(move || {
            let inside = match (focused_element(), dialog.cast::<web_sys::Node>()) {
                (Some(focused), Some(node)) => node.contains(Some(&focused)),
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
    let on_keydown = {
        let callback = props.on_close.clone();
        Callback::from(move |event: KeyboardEvent| {
            if event.key() == "Escape" {
                callback.emit(());
            }
        })
    };
    let wrap_to = |target: &NodeRef| {
        let target = target.clone();
        Callback::from(move |_: FocusEvent| focus_node(&target))
    };
    let invite = |choice: &Choice| {
        let key = format!("{}:{}", choice.table_id, choice.player_id);
        let (table_id, player_id) = (choice.table_id.clone(), choice.player_id.clone());
        let sent = sent.clone();
        Callback::from(move |_: MouseEvent| {
            let mut now = (*sent).clone();
            now.insert(key.clone(), Sent::Sending);
            sent.set(now.clone());
            let (sent, key, table_id, player_id) = (sent.clone(), key.clone(), table_id.clone(), player_id.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = lobby_data::invite_friend(&table_id, &player_id).await;
                // This dialog sends one invitation at a time, so the
                // snapshot taken above is still current.
                let mut after = now;
                after.insert(
                    key,
                    match result {
                        Ok(()) => Sent::Done,
                        Err(error) => Sent::Failed(error),
                    },
                );
                sent.set(after);
            });
        })
    };
    let busy = sent.values().any(|state| *state == Sent::Sending);

    html! {
        // Carries the lobby's variables and control styles wherever it is mounted.
        <div class="lobby-page invite-host">
            <div class="lobby-overlay" onclick={close.clone()} onkeydown={on_keydown}>
                <div
                    ref={dialog}
                    class="lobby-dialog invite-dialog"
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="invite-dialog-title"
                    tabindex="-1"
                    onclick={|event: MouseEvent| event.stop_propagation()}
                >
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&last)}></span>
                    <header class="lobby-dialog-head">
                        <div>
                            <h3 id="invite-dialog-title">{&props.title}</h3>
                            <p class="lobby-dialog-sub">{&props.intro}</p>
                        </div>
                        <button ref={first.clone()} type="button" class="lobby-dialog-close" aria-label="Close" onclick={close.clone()}>{"×"}</button>
                    </header>
                    <div class="lobby-dialog-body">
                        <p class="lobby-hint invite-note">
                            {"An invitation is a notification with a link to the table. It does not reserve a seat or chips for them, and a seat can be taken before they arrive."}
                        </p>
                        { match (&props.choices, &props.load_error) {
                            (_, Some(error)) => html! {
                                <div class="lobby-notice error inline in-dialog" role="alert">{error}</div>
                            },
                            (None, None) => html! { <p class="invite-empty" role="status" aria-busy="true">{"Loading…"}</p> },
                            (Some(choices), None) if choices.is_empty() => html! {
                                <p class="invite-empty" role="status">{&props.empty}</p>
                            },
                            (Some(choices), None) => html! {
                                <ul class="invite-list">
                                    { for choices.iter().map(|choice| {
                                        let key = format!("{}:{}", choice.table_id, choice.player_id);
                                        let state = sent.get(&key);
                                        html! {
                                            <li class="invite-row">
                                                <span class={classes!("player-avatar", choice.lit.then_some("online"))} aria-hidden="true">{initial(&choice.label)}</span>
                                                <span class="invite-row-text">
                                                    <span class="invite-row-name">{&choice.label}</span>
                                                    <span class="invite-row-detail">{&choice.detail}</span>
                                                </span>
                                                { match state {
                                                    Some(Sent::Done) => html! { <span class="invite-sent" role="status">{"Invitation sent"}</span> },
                                                    Some(Sent::Sending) => html! {
                                                        <button type="button" class="lobby-btn secondary small invite-send" disabled=true>{"Sending…"}</button>
                                                    },
                                                    _ => html! {
                                                        <button type="button" class="lobby-btn secondary small invite-send" disabled={busy}
                                                            aria-label={choice.action.clone()} onclick={invite(choice)}>
                                                            { if state.is_some() { "Try again" } else { "Invite" } }
                                                        </button>
                                                    },
                                                } }
                                                if let Some(Sent::Failed(error)) = state {
                                                    <p class="lobby-field-error invite-error" role="alert">{error}</p>
                                                }
                                            </li>
                                        }
                                    }) }
                                </ul>
                            },
                        } }
                    </div>
                    <footer class="lobby-dialog-foot">
                        <button ref={last.clone()} type="button" class="lobby-btn primary invite-close" onclick={close}>{"Done"}</button>
                    </footer>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&first)}></span>
                </div>
            </div>
        </div>
    }
}

// ---------------------------------------------------------------------------
// Pick friends for one table
// ---------------------------------------------------------------------------

#[derive(Properties, PartialEq)]
pub struct InviteFriendsDialogProps {
    /// A listed public cash table (the server refuses any other).
    pub table_id: String,
    pub table_name: String,
    pub on_close: Callback<()>,
    /// Friends already known to the caller; loaded here when absent.
    #[prop_or_default]
    pub friends: Option<Vec<Friend>>,
}

/// Invite accepted friends to one table. Self-contained: it loads the friends
/// list when none is passed and brings the lobby's styling with it, so any
/// page can mount it.
#[function_component(InviteFriendsDialog)]
pub fn invite_friends_dialog(props: &InviteFriendsDialogProps) -> Html {
    let loaded = use_state(|| None::<Result<Vec<Friend>, String>>);
    {
        let loaded = loaded.clone();
        let needed = props.friends.is_none();
        use_effect_with((), move |_| {
            if needed {
                wasm_bindgen_futures::spawn_local(async move {
                    loaded.set(Some(match lobby_data::load_social().await {
                        Ok(Some(social)) => Ok(social.friends),
                        Ok(None) => Err("This server has no friends list.".to_string()),
                        Err(error) => Err(format!("Could not load your friends: {}", lobby_data::error_text(error))),
                    }));
                });
            }
        });
    }
    let (friends, load_error) = match (&props.friends, &*loaded) {
        (Some(friends), _) => (Some(friends.clone()), None),
        (None, Some(Ok(friends))) => (Some(friends.clone()), None),
        (None, Some(Err(error))) => (None, Some(error.clone())),
        (None, None) => (None, None),
    };
    let choices = friends.map(|friends| {
        friends
            .iter()
            .map(|friend| Choice {
                table_id: props.table_id.clone(),
                player_id: friend.user_id.clone(),
                label: friend.display_name.clone(),
                detail: if friend.is_online { "Online".to_string() } else { "Offline: they will see it when they next sign in".to_string() },
                lit: friend.is_online,
                action: format!("Invite {} to {}", friend.display_name, props.table_name),
            })
            .collect::<Vec<_>>()
    });
    html! {
        <InviteDialog
            title={format!("Invite friends to {}", props.table_name)}
            intro={"Only your accepted friends can be invited.".to_string()}
            {choices}
            empty={"You have no friends yet. Find players in the lobby's Find tab and send a friend request first.".to_string()}
            {load_error}
            on_close={props.on_close.clone()}
        />
    }
}

// ---------------------------------------------------------------------------
// Pick a table for one friend
// ---------------------------------------------------------------------------

#[derive(Properties, PartialEq)]
pub struct InviteToTableDialogProps {
    pub friend_id: String,
    pub friend_name: String,
    /// Listed public cash tables, the player's own seats first.
    pub tables: Vec<InviteTable>,
    pub on_close: Callback<()>,
}

#[function_component(InviteToTableDialog)]
pub fn invite_to_table_dialog(props: &InviteToTableDialogProps) -> Html {
    let choices: Vec<Choice> = props
        .tables
        .iter()
        .map(|table| Choice {
            table_id: table.id.clone(),
            player_id: props.friend_id.clone(),
            label: table.name.clone(),
            detail: if table.seated { format!("You are seated here · {}", table.detail) } else { table.detail.clone() },
            lit: table.seated,
            action: format!("Invite {} to {}", props.friend_name, table.name),
        })
        .collect();
    html! {
        <InviteDialog
            title={format!("Invite {} to a table", props.friend_name)}
            intro={"Choose a table from the public list. Private tables cannot be shared this way: copy their invite link instead.".to_string()}
            choices={Some(choices)}
            empty={"There is no public table to invite them to. Create one first.".to_string()}
            on_close={props.on_close.clone()}
        />
    }
}
