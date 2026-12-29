// Private clubs: `/clubs` (my clubs, invitations, requests, create, join by
// code) and `/clubs/:id` (one club, for its active members).
//
// Nothing here is optimistic: every change is sent, and the lists are read
// again from the server before they are shown as changed. A join code is
// only ever typed or pasted into the form; it is never read from, or put
// into, a URL, and never logged.
use gloo_events::EventListener;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::auth::{use_focus_request, FormField};
use crate::components::support::TextArea;
use crate::services::club_service::{self, ClubAction, ClubRole, ClubSummary};
use crate::services::notification_service::CLUB_EVENT;
use crate::types::AppRoute;

mod club;

pub use club::ClubPage;

/// The club a `primo-club` event is about (`detail.clubId`).
pub(crate) fn event_club(event: &Event) -> Option<String> {
    js_sys::Reflect::get(event, &"detail".into())
        .ok()
        .and_then(|detail| js_sys::Reflect::get(&detail, &"clubId".into()).ok())
        .and_then(|club| club.as_string())
}

/// What happened, when the event comes from a `club_changed` frame
/// (`detail.action`, e.g. "role", "remove", "ban", "archive"); "inbox" when
/// only a club item arrived or went away.
pub(crate) fn event_action(event: &Event) -> String {
    js_sys::Reflect::get(event, &"detail".into())
        .ok()
        .and_then(|detail| js_sys::Reflect::get(&detail, &"action".into()).ok())
        .and_then(|action| action.as_string())
        .unwrap_or_default()
}

/// Whether a `club_changed` action can end the receiver's access to the
/// club. The frame for "remove", "ban", "leave", "reject" and "decline" only
/// goes to the player concerned; "archive" and "suspend" go to every member.
pub(crate) fn ends_access(action: &str) -> bool {
    matches!(action, "remove" | "ban" | "leave" | "reject" | "decline" | "archive" | "suspend")
}

pub(crate) fn role_tag(role: ClubRole) -> Html {
    html! { <span class={classes!("cl-role", role.wire())} data-testid="club-role">{role.label()}</span> }
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Failed(String),
    Ready(Vec<ClubSummary>),
}

/// A message under the lists: what the last action did, or why it failed.
#[derive(Clone, PartialEq)]
pub(crate) enum Note {
    None,
    Good(String),
    Bad(String),
}

pub(crate) fn note_line(note: &Note, id: &'static str) -> Html {
    match note {
        Note::None => html! {},
        Note::Good(text) => html! { <p class="form-status success" role="status" {id}>{text}</p> },
        Note::Bad(text) => html! { <p class="form-status failure" role="alert" {id}>{text}</p> },
    }
}

/// `/clubs`: the signed-in player's clubs, invitations and requests.
#[function_component(ClubsPage)]
pub fn clubs_page() -> Html {
    let loaded = use_state(|| Loaded::Loading);
    let attempt = use_state(|| 0u32);
    let busy = use_state(|| false);
    let note = use_state(|| Note::None);

    {
        let loaded = loaded.clone();
        use_effect_with(*attempt, move |attempt| {
            if *attempt == 0 {
                loaded.set(Loaded::Loading);
            }
            wasm_bindgen_futures::spawn_local(async move {
                loaded.set(match club_service::my_clubs().await {
                    Ok(clubs) => Loaded::Ready(clubs),
                    Err(error) => Loaded::Failed(club_service::failure_text(&error)),
                });
            });
        });
    }
    // An invitation, an approval or a removal arrived: read the list again.
    {
        let attempt = attempt.setter();
        let counter = use_mut_ref(|| 0u32);
        use_effect_with((), move |_| {
            let listener = web_sys::window().map(|window| {
                EventListener::new(&window, CLUB_EVENT, move |_| {
                    let mut counter = counter.borrow_mut();
                    *counter += 1;
                    attempt.set(1000 + *counter);
                })
            });
            move || drop(listener)
        });
    }
    let reload = {
        let attempt = attempt.clone();
        Callback::from(move |_: ()| attempt.set(*attempt + 1))
    };

    // Accept, decline or withdraw; then show what the server now says.
    let answer = {
        let (busy, note, reload) = (busy.clone(), note.clone(), reload.clone());
        move |club: &ClubSummary, action: ClubAction, done: String| {
            let (busy, note, reload, id) = (busy.clone(), note.clone(), reload.clone(), club.id.clone());
            Callback::from(move |_: MouseEvent| {
                if *busy {
                    return;
                }
                busy.set(true);
                note.set(Note::None);
                let (busy, note, reload, id, action, done) =
                    (busy.clone(), note.clone(), reload.clone(), id.clone(), action.clone(), done.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    match club_service::act(&id, &action).await {
                        Ok(_) => note.set(Note::Good(done)),
                        Err(error) => note.set(Note::Bad(club_service::failure_text(&error))),
                    }
                    reload.emit(());
                    busy.set(false);
                });
            })
        }
    };

    let body = match &*loaded {
        Loaded::Loading => html! {
            <div class="sp-state-box" role="status">
                <div class="spinner" aria-hidden="true"></div>
                <p>{"Loading your clubs…"}</p>
            </div>
        },
        Loaded::Failed(error) => {
            let reload = reload.clone();
            html! {
                <div class="sp-state-box" role="alert">
                    <p>{format!("Could not load your clubs: {}", error)}</p>
                    <button type="button" class="btn btn-secondary" onclick={Callback::from(move |_: MouseEvent| reload.emit(()))}>{"Try again"}</button>
                </div>
            }
        }
        Loaded::Ready(clubs) => {
            let active: Vec<&ClubSummary> = clubs.iter().filter(|club| club.is_active()).collect();
            let invited: Vec<&ClubSummary> = clubs.iter().filter(|club| club.is_invited()).collect();
            let pending: Vec<&ClubSummary> = clubs.iter().filter(|club| club.is_pending()).collect();
            let owned = active.iter().filter(|club| club.role.is_owner()).count();
            html! {
                <>
                    <section class="cl-card" aria-labelledby="clubs-mine-title">
                        <h2 id="clubs-mine-title">{"Your clubs"}</h2>
                        if active.is_empty() {
                            <p class="sp-sub" data-testid="clubs-empty">{"You are not a member of any club yet. Create one, or join one with a code or an invitation."}</p>
                        } else {
                            <ul class="cl-list" data-testid="clubs-active">
                                { for active.iter().map(|club| html! {
                                    <li key={club.id.clone()}>
                                        <Link<AppRoute> to={AppRoute::Club { id: club.id.clone() }} classes="cl-row">
                                            <span class="cl-row-name">{&club.name}</span>
                                            <span class="cl-row-meta">
                                                {role_tag(club.role)}
                                                if club.is_suspended() {
                                                    <span class="cl-status suspended">{"Suspended by staff"}</span>
                                                }
                                            </span>
                                            if !club.description.is_empty() {
                                                <span class="cl-row-text">{&club.description}</span>
                                            }
                                        </Link<AppRoute>>
                                    </li>
                                }) }
                            </ul>
                        }
                    </section>
                    if !invited.is_empty() {
                        <section class="cl-card" aria-labelledby="clubs-invited-title">
                            <h2 id="clubs-invited-title">{"Invitations"}</h2>
                            <ul class="cl-list" data-testid="clubs-invited">
                                { for invited.iter().map(|club| html! {
                                    <li key={club.id.clone()} class="cl-row">
                                        <span class="cl-row-name">{&club.name}</span>
                                        if !club.description.is_empty() {
                                            <span class="cl-row-text">{&club.description}</span>
                                        }
                                        <span class="cl-row-actions">
                                            <button type="button" class="btn btn-primary cl-small" disabled={*busy}
                                                onclick={answer(club, ClubAction::Accept, format!("You joined {}.", club.name))}>
                                                {"Accept"}<span class="sr-only">{format!(" the invitation to {}", club.name)}</span>
                                            </button>
                                            <button type="button" class="btn btn-secondary cl-small" disabled={*busy}
                                                onclick={answer(club, ClubAction::Decline, format!("You declined the invitation to {}.", club.name))}>
                                                {"Decline"}<span class="sr-only">{format!(" the invitation to {}", club.name)}</span>
                                            </button>
                                        </span>
                                    </li>
                                }) }
                            </ul>
                        </section>
                    }
                    if !pending.is_empty() {
                        <section class="cl-card" aria-labelledby="clubs-pending-title">
                            <h2 id="clubs-pending-title">{"Waiting for approval"}</h2>
                            <p class="sp-sub">{"You asked to join these clubs. A moderator of the club decides; you can open the club once you are approved."}</p>
                            <ul class="cl-list" data-testid="clubs-pending">
                                { for pending.iter().map(|club| html! {
                                    <li key={club.id.clone()} class="cl-row">
                                        <span class="cl-row-name">{&club.name}</span>
                                        <span class="cl-row-actions">
                                            <button type="button" class="btn btn-secondary cl-small" disabled={*busy}
                                                onclick={answer(club, ClubAction::Decline, format!("You withdrew your request to join {}.", club.name))}>
                                                {"Withdraw request"}<span class="sr-only">{format!(" to join {}", club.name)}</span>
                                            </button>
                                        </span>
                                    </li>
                                }) }
                            </ul>
                        </section>
                    }
                    { note_line(&note, "clubs-note") }
                    <div class="cl-grid">
                        <CreateClub {owned} />
                        <JoinByCode on_sent={reload.clone()} />
                    </div>
                </>
            }
        }
    };

    html! {
        <div class="sp-page cl-page">
            <header class="sp-header">
                <div>
                    <h1>{"Clubs"}</h1>
                    <p class="sp-sub">{"Private clubs for home games. Only members can see a club's tables and tournaments."}</p>
                </div>
            </header>
            {body}
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct CreateProps {
    /// Clubs the player owns now.
    owned: usize,
}

#[function_component(CreateClub)]
fn create_club(props: &CreateProps) -> Html {
    let name = use_state(String::new);
    let description = use_state(String::new);
    let errors = use_state(std::collections::HashMap::<&'static str, String>::new);
    let failure = use_state(|| None::<String>);
    let busy = use_state(|| false);
    let focus = use_focus_request();
    let navigator = use_navigator();
    let at_limit = props.owned >= club_service::OWNED_MAX;

    let on_name = {
        let (name, errors) = (name.clone(), errors.clone());
        Callback::from(move |value: String| {
            name.set(value);
            errors.set(Default::default());
        })
    };
    let on_description = {
        let (description, errors) = (description.clone(), errors.clone());
        Callback::from(move |value: String| {
            description.set(value);
            errors.set(Default::default());
        })
    };
    let on_submit = {
        let (name, description, errors, failure, busy, focus) =
            (name.clone(), description.clone(), errors.clone(), failure.clone(), busy.clone(), focus.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *busy {
                return;
            }
            let mut found = std::collections::HashMap::new();
            if let Err(text) = club_service::validate_name(&name) {
                found.insert("club-name", text);
            }
            if let Err(text) = club_service::validate_description(&description) {
                found.insert("club-description", text);
            }
            if !found.is_empty() {
                let first = if found.contains_key("club-name") { "club-name" } else { "club-description" };
                errors.set(found);
                focus.set((focus.0.wrapping_add(1), Some(first)));
                return;
            }
            busy.set(true);
            failure.set(None);
            let (name, description, failure, busy, navigator) =
                ((*name).clone(), (*description).clone(), failure.clone(), busy.clone(), navigator.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match club_service::create_club(&name, &description).await {
                    Ok(id) => {
                        if let Some(navigator) = navigator {
                            navigator.push(&AppRoute::Club { id });
                        }
                    }
                    Err(error) => {
                        failure.set(Some(club_service::failure_text(&error)));
                        busy.set(false);
                    }
                }
            });
        })
    };

    html! {
        <section class="cl-card" aria-labelledby="clubs-create-title">
            <h2 id="clubs-create-title">{"Create a club"}</h2>
            <p class="sp-sub">
                {format!(
                    "You become its owner. You can own up to {} clubs; you own {} now.",
                    club_service::OWNED_MAX, props.owned
                )}
            </p>
            if at_limit {
                <p class="form-status failure" data-testid="club-create-limit">
                    {format!("You already own {} clubs, which is the limit. Archive or transfer one to create another.", club_service::OWNED_MAX)}
                </p>
            } else {
                <form class="sp-form" onsubmit={on_submit} novalidate=true>
                    <FormField
                        id="club-name"
                        label="Name"
                        autocomplete="off"
                        hint={format!("{} to {} characters.", club_service::NAME_MIN, club_service::NAME_MAX)}
                        maxlength={club_service::NAME_MAX}
                        value={(*name).clone()}
                        on_input={on_name}
                        error={errors.get("club-name").cloned()}
                        disabled={*busy}
                        required=true
                    />
                    <TextArea
                        id="club-description"
                        label="Description (optional)"
                        value={(*description).clone()}
                        on_input={on_description}
                        max={club_service::DESCRIPTION_MAX}
                        rows={3}
                        error={errors.get("club-description").cloned()}
                        disabled={*busy}
                    />
                    if let Some(failure) = &*failure {
                        <p class="form-status failure" role="alert" id="club-create-failure">{failure}</p>
                    }
                    <button type="submit" class="btn btn-primary" id="club-create" disabled={*busy}>
                        { if *busy { "Creating…" } else { "Create club" } }
                    </button>
                </form>
            }
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct JoinProps {
    on_sent: Callback<()>,
}

#[function_component(JoinByCode)]
fn join_by_code(props: &JoinProps) -> Html {
    let code = use_state(String::new);
    let error = use_state(|| None::<String>);
    let note = use_state(|| Note::None);
    let busy = use_state(|| false);
    let focus = use_focus_request();

    let on_code = {
        let (code, error) = (code.clone(), error.clone());
        Callback::from(move |value: String| {
            code.set(value);
            error.set(None);
        })
    };
    let on_submit = {
        let (code, error, note, busy, focus, on_sent) =
            (code.clone(), error.clone(), note.clone(), busy.clone(), focus.clone(), props.on_sent.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *busy {
                return;
            }
            let parsed = match club_service::parse_code(&code) {
                Ok(parsed) => parsed,
                Err(text) => {
                    error.set(Some(text));
                    focus.set((focus.0.wrapping_add(1), Some("club-code")));
                    return;
                }
            };
            busy.set(true);
            note.set(Note::None);
            let (code, note, busy, on_sent) = (code.clone(), note.clone(), busy.clone(), on_sent.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match club_service::join_by_code(&parsed).await {
                    Ok(_) => {
                        code.set(String::new());
                        note.set(Note::Good(
                            "Request sent. A moderator of the club has to approve it before you can open the club; it is listed under \"Waiting for approval\" until then.".to_string(),
                        ));
                        on_sent.emit(());
                    }
                    Err(error) if club_service::is_unavailable(&error) => note.set(Note::Bad(
                        "No club you can join uses this code. A code stops working when the club's managers replace it.".to_string(),
                    )),
                    Err(error) if club_service::is_conflict(&error) => {
                        note.set(Note::Bad(
                            "You already belong to this club, have already asked to join it, or have an invitation to it. Look in the lists above.".to_string(),
                        ));
                        on_sent.emit(());
                    }
                    Err(error) => note.set(Note::Bad(club_service::failure_text(&error))),
                }
                busy.set(false);
            });
        })
    };

    html! {
        <section class="cl-card" aria-labelledby="clubs-join-title">
            <h2 id="clubs-join-title">{"Join with a code"}</h2>
            <p class="sp-sub">{"A club's managers can give you its join code. Joining with a code is a request: a moderator of the club must approve it."}</p>
            <form class="sp-form" onsubmit={on_submit} novalidate=true>
                <FormField
                    id="club-code"
                    label="Join code"
                    autocomplete="off"
                    hint={"Paste the code exactly as you received it. Treat it like a password: do not post it publicly.".to_string()}
                    value={(*code).clone()}
                    on_input={on_code}
                    error={(*error).clone()}
                    disabled={*busy}
                    required=true
                />
                { note_line(&note, "club-join-note") }
                <button type="submit" class="btn btn-secondary" id="club-join" disabled={*busy}>
                    { if *busy { "Sending…" } else { "Ask to join" } }
                </button>
            </form>
        </section>
    }
}
