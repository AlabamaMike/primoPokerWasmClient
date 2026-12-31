// `/clubs/:id`: one club, as an active member sees it, with the controls of
// the member's role. Anyone else (invited, waiting for approval, removed,
// banned, or when staff suspended the club) sees their state and never the
// club's lobby: the server answers all of them 404.
use std::rc::Rc;

use gloo_events::EventListener;
use yew::prelude::*;
use yew_router::prelude::*;

use super::{ends_access, event_action, event_club, note_line, role_tag, Note};
use crate::components::auth::{use_focus_request, FormField};
use crate::components::lobby::{ClubGames, ClubLeagues};
use crate::components::support::TextArea;
use crate::services::club_service::{self, ClubAction, ClubLobby, ClubMember, ClubRole, ClubSummary};
use crate::services::notification_service::{CLUB_EVENT, RECONNECT_EVENT};
use crate::services::support_service::millis_text;
use crate::services::auth_service;
use crate::types::AppRoute;
use crate::utils::format;

/// Added to the note when rooms did not confirm a membership change.
const NOT_SYNCHRONIZED: &str = " The change is saved, but an open game of the club has not confirmed it yet; that game checks the membership again at its next activity.";

fn when(millis: f64) -> String {
    format::timestamp(&millis_text(millis))
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Failed(String),
    Ready(Rc<ClubLobby>),
    /// Not open to this player; the membership, if the list still has one.
    Outside(Option<ClubSummary>),
    /// The player just left or archived the club.
    Gone(String),
}

/// Something to send, and what to say when the server accepted it.
#[derive(Clone, PartialEq)]
struct Request {
    action: ClubAction,
    done: String,
}

/// A request that is only sent after the player confirmed it.
#[derive(Clone, PartialEq)]
struct Confirm {
    title: String,
    text: String,
    button: &'static str,
    request: Request,
}

#[derive(Properties, PartialEq)]
pub struct ClubPageProps {
    pub id: String,
}

#[function_component(ClubPage)]
pub fn club_page(props: &ClubPageProps) -> Html {
    let loaded = use_state(|| Loaded::Loading);
    // This player is leaving or archiving the club from this page.
    let left = use_mut_ref(|| false);
    let attempt = use_state(|| 0u32);
    let busy = use_state(|| false);
    let note = use_state(|| Note::None);
    let confirm = use_state(|| None::<Confirm>);
    // Counts accepted changes, so the small forms clear their drafts.
    let accepted = use_state(|| 0u32);
    let me = use_memo((), |_| auth_service::stored_user().map(|user| user.id.to_string()).unwrap_or_default());

    {
        let (loaded, left) = (loaded.clone(), left.clone());
        use_effect_with((props.id.clone(), *attempt), move |(id, attempt)| {
            let id = id.clone();
            // A reload keeps the club on screen until the answer is in.
            if *attempt == 0 {
                loaded.set(Loaded::Loading);
            }
            wasm_bindgen_futures::spawn_local(async move {
                let next = match club_service::club_lobby(&id).await {
                    Ok(club) => Loaded::Ready(Rc::new(club)),
                    Err(error) if club_service::is_unavailable(&error) => {
                        // Say why, as far as the list of memberships knows.
                        match club_service::my_clubs().await {
                            Ok(clubs) => Loaded::Outside(clubs.into_iter().find(|club| club.id == id)),
                            Err(_) => Loaded::Outside(None),
                        }
                    }
                    Err(error) => Loaded::Failed(club_service::failure_text(&error)),
                };
                // A farewell message stays until the player moves on.
                if !(*left.borrow() && matches!(next, Loaded::Outside(_))) {
                    loaded.set(next);
                }
            });
        });
    }
    let bump = {
        let counter = use_mut_ref(|| 0u32);
        let attempt = attempt.setter();
        Callback::from(move |_: ()| {
            let mut counter = counter.borrow_mut();
            *counter += 1;
            attempt.set(*counter);
        })
    };
    // The club changed (`club_changed` on the notification socket), or a
    // notification about it arrived or was withdrawn. When the change can
    // have ended this player's access, what is on screen is cleared at once
    // and the answer to the new read decides what is shown.
    {
        let (bump, loaded, left) = (bump.clone(), loaded.clone(), left.clone());
        use_effect_with(props.id.clone(), move |id| {
            let id = id.clone();
            let listener = web_sys::window().map(|window| {
                EventListener::new(&window, CLUB_EVENT, move |event| {
                    if event_club(event).as_deref() == Some(id.as_str()) {
                        // After leaving or archiving here, the farewell stays.
                        if ends_access(&event_action(event)) && !*left.borrow() {
                            loaded.set(Loaded::Loading);
                        }
                        bump.emit(());
                    }
                })
            });
            move || drop(listener)
        });
    }

    // Changes are pushed, so the page no longer re-reads on a timer. It does
    // read again when live updates reconnect and when the tab is shown again:
    // a frame sent while this tab was not connected is not sent twice.
    // Members' online state is only as fresh as the last read.
    {
        let bump = bump.clone();
        use_effect_with(props.id.clone(), move |_| {
            let window = web_sys::window();
            let reconnected = window.as_ref().map(|window| {
                let bump = bump.clone();
                EventListener::new(window, RECONNECT_EVENT, move |_| bump.emit(()))
            });
            let shown = window.and_then(|window| window.document()).map(|document| {
                let watched = document.clone();
                EventListener::new(&document, "visibilitychange", move |_| {
                    if !watched.hidden() {
                        bump.emit(());
                    }
                })
            });
            move || drop((reconnected, shown))
        });
    }

    // Send one change. Nothing on screen changes until the club has been
    // read again; a conflict reloads before the player tries again.
    let send = {
        let (busy, note, loaded, accepted, bump, id, left) =
            (busy.clone(), note.clone(), loaded.clone(), accepted.clone(), bump.clone(), props.id.clone(), left.clone());
        Callback::from(move |request: Request| {
            if *busy {
                return;
            }
            busy.set(true);
            note.set(Note::None);
            let farewell = matches!(request.action, ClubAction::Leave | ClubAction::Archive);
            *left.borrow_mut() = farewell;
            let (busy, note, loaded, accepted, bump, id, left) =
                (busy.clone(), note.clone(), loaded.clone(), accepted.clone(), bump.clone(), id.clone(), left.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match club_service::act(&id, &request.action).await {
                    Ok(receipt) => {
                        let mut text = request.done.clone();
                        if !receipt.synchronized {
                            text.push_str(NOT_SYNCHRONIZED);
                        }
                        accepted.set(*accepted + 1);
                        if matches!(request.action, ClubAction::Leave | ClubAction::Archive) {
                            loaded.set(Loaded::Gone(text));
                        } else {
                            note.set(Note::Good(text));
                            bump.emit(());
                        }
                    }
                    Err(error) => {
                        *left.borrow_mut() = false;
                        note.set(Note::Bad(club_service::failure_text(&error)));
                        // What is on screen may be out of date: read it again.
                        if club_service::is_conflict(&error) || club_service::is_unavailable(&error) || club_service::is_forbidden(&error) {
                            bump.emit(());
                        }
                    }
                }
                busy.set(false);
            });
        })
    };
    let ask = {
        let confirm = confirm.clone();
        Callback::from(move |question: Confirm| confirm.set(Some(question)))
    };
    let on_refresh = {
        let bump = bump.clone();
        Callback::from(move |_: MouseEvent| bump.emit(()))
    };

    let body = match &*loaded {
        Loaded::Loading => html! {
            <div class="sp-state-box" role="status">
                <div class="spinner" aria-hidden="true"></div>
                <p>{"Loading the club…"}</p>
            </div>
        },
        Loaded::Failed(error) => html! {
            <div class="sp-state-box" role="alert">
                <p>{format!("Could not load the club: {}", error)}</p>
                <button type="button" class="btn btn-secondary" onclick={on_refresh.clone()}>{"Try again"}</button>
            </div>
        },
        Loaded::Gone(text) => html! {
            <div class="sp-state-box" data-testid="club-gone" role="status">
                <p>{text}</p>
                <Link<AppRoute> to={AppRoute::Clubs} classes="btn btn-primary">{"Back to my clubs"}</Link<AppRoute>>
            </div>
        },
        Loaded::Outside(membership) => outside(membership.as_ref(), &send, *busy, &note),
        Loaded::Ready(club) => html! {
            <>
                <header class="sp-header cl-header">
                    <div>
                        <h1 class="sp-subject" data-testid="club-name">{&club.name}</h1>
                        if !club.description.is_empty() {
                            <p class="cl-description" data-testid="club-description">{&club.description}</p>
                        }
                        <p class="cl-row-meta">
                            <span class="sp-sub">{"Your role:"}</span>
                            {role_tag(club.role)}
                            <span class={classes!("cl-status", club.status.clone())} data-testid="club-status">
                                { match club.status.as_str() {
                                    "active" => "Active".to_string(),
                                    "suspended" => "Suspended by staff".to_string(),
                                    "archived" => "Archived".to_string(),
                                    other => format::field_label(other),
                                } }
                            </span>
                            <span class="sp-sub">{format!("Created {}", when(club.created))}</span>
                        </p>
                    </div>
                    <button type="button" class="btn btn-secondary" id="club-refresh" onclick={on_refresh.clone()}>{"Refresh"}</button>
                </header>
                { note_line(&note, "club-note") }
                <section class="cl-card cl-games" aria-label="Games of this club" data-testid="club-games">
                    // The parts inside start at h3; this keeps the outline whole.
                    <h2 class="sr-only">{"Games"}</h2>
                    <ClubGames
                        club_id={club.id.clone()}
                        club_name={club.name.clone()}
                        can_host={club.role.can_host()}
                        tables={club.tables.clone()}
                        tournaments={club.tournaments.clone()}
                        on_changed={bump.clone()}
                    />
                </section>
                // Leagues: seasons of scheduled club tournaments. The
                // component reads for itself and names its own section
                // (`data-testid="club-leagues"`); the card is ours.
                <div class="cl-card cl-games cl-leagues">
                    <h2 class="sr-only">{"League play"}</h2>
                    <ClubLeagues
                        club_id={club.id.clone()}
                        club_name={club.name.clone()}
                        can_host={club.role.can_host()}
                        on_changed={bump.clone()}
                    />
                </div>
                // Competitions inside the club and against other clubs
                // (community games). The component reads for itself.
                <crate::components::community::ClubCompetitions club_id={club.id.clone()} club_name={club.name.clone()} can_manage={club.role.can_host()} />
                <Members club={club.clone()} me={(*me).clone()} busy={*busy} send={send.clone()} ask={ask.clone()} />
                <Standings club={club.clone()} me={(*me).clone()} />
                if club.role.can_moderate() {
                    <Invite club={club.clone()} busy={*busy} send={send.clone()} />
                    <Requests club={club.clone()} busy={*busy} send={send.clone()} />
                }
                if club.role.can_host() {
                    <Settings club={club.clone()} busy={*busy} send={send.clone()} ask={ask.clone()} accepted={*accepted} />
                }
                <Membership club={club.clone()} busy={*busy} send={send.clone()} ask={ask.clone()} accepted={*accepted} />
                if club.role.can_moderate() {
                    <History club={club.clone()} />
                }
            </>
        },
    };

    let dialog = (*confirm).clone().map(|question| {
        let cancel = {
            let confirm = confirm.clone();
            Callback::from(move |_: MouseEvent| confirm.set(None))
        };
        let go = {
            let (confirm, send, request) = (confirm.clone(), send.clone(), question.request.clone());
            Callback::from(move |_: MouseEvent| {
                confirm.set(None);
                send.emit(request.clone());
            })
        };
        html! { <ConfirmDialog title={question.title} text={question.text} button={question.button} {cancel} {go} /> }
    });

    html! {
        <div class="sp-page cl-page">
            <Link<AppRoute> to={AppRoute::Clubs} classes="sp-back">{"← My clubs"}</Link<AppRoute>>
            {body}
            { for dialog }
        </div>
    }
}

/// What someone who cannot open the club is told.
fn outside(membership: Option<&ClubSummary>, send: &Callback<Request>, busy: bool, note: &Note) -> Html {
    let act = |action: ClubAction, done: String| {
        let send = send.clone();
        Callback::from(move |_: MouseEvent| send.emit(Request { action: action.clone(), done: done.clone() }))
    };
    let inner = match membership {
        Some(club) if club.is_suspended() => html! {
            <>
                <h1 class="sp-subject">{&club.name}</h1>
                <p data-testid="club-outside">{"Platform staff have suspended this club. Its games are closed and nobody can open it until staff restore it."}</p>
            </>
        },
        Some(club) if club.is_invited() => html! {
            <>
                <h1 class="sp-subject">{&club.name}</h1>
                <p data-testid="club-outside">{"You have been invited to this club. You can see its games and members once you accept."}</p>
                <p class="cl-row-actions">
                    <button type="button" class="btn btn-primary" id="club-accept" disabled={busy}
                        onclick={act(ClubAction::Accept, format!("You joined {}.", club.name))}>{"Accept invitation"}</button>
                    <button type="button" class="btn btn-secondary" id="club-decline" disabled={busy}
                        onclick={act(ClubAction::Decline, "You declined the invitation.".to_string())}>{"Decline"}</button>
                </p>
            </>
        },
        Some(club) if club.is_pending() => html! {
            <>
                <h1 class="sp-subject">{&club.name}</h1>
                <p data-testid="club-outside">{"You asked to join this club. A moderator of the club has to approve the request before you can see its games and members."}</p>
                <p class="cl-row-actions">
                    <button type="button" class="btn btn-secondary" id="club-withdraw" disabled={busy}
                        onclick={act(ClubAction::Decline, "You withdrew your request.".to_string())}>{"Withdraw request"}</button>
                </p>
            </>
        },
        _ => html! {
            <>
                <h1 class="sp-subject">{"Club not available"}</h1>
                <p data-testid="club-outside">{"This club is not open to you. You are not a member of it, you were removed from it, or it was archived. A club's page, games and members are only shown to its members."}</p>
            </>
        },
    };
    html! {
        <div class="sp-state-box cl-outside">
            {inner}
            { note_line(note, "club-note") }
            <Link<AppRoute> to={AppRoute::Clubs} classes="btn btn-secondary">{"My clubs"}</Link<AppRoute>>
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct ConfirmProps {
    title: String,
    text: String,
    button: &'static str,
    cancel: Callback<MouseEvent>,
    go: Callback<MouseEvent>,
}

#[function_component(ConfirmDialog)]
fn confirm_dialog(props: &ConfirmProps) -> Html {
    // Keyboard focus starts on the safe choice.
    use_effect_with((), |_| crate::components::auth::focus_by_id("club-confirm-cancel"));
    let on_key = {
        let cancel = props.cancel.clone();
        Callback::from(move |event: KeyboardEvent| {
            if event.key() == "Escape" {
                if let Ok(click) = MouseEvent::new("click") {
                    cancel.emit(click);
                }
            }
        })
    };
    html! {
        <div class="cl-backdrop" onkeydown={on_key}>
            <div class="cl-dialog" role="alertdialog" aria-modal="true" aria-labelledby="club-confirm-title" aria-describedby="club-confirm-text">
                <h2 id="club-confirm-title">{&props.title}</h2>
                <p id="club-confirm-text">{&props.text}</p>
                <div class="cl-row-actions">
                    <button type="button" class="btn btn-secondary" id="club-confirm-cancel" onclick={props.cancel.clone()}>{"Cancel"}</button>
                    <button type="button" class="btn btn-danger" id="club-confirm-go" onclick={props.go.clone()}>{props.button}</button>
                </div>
            </div>
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct MembersProps {
    club: Rc<ClubLobby>,
    me: String,
    busy: bool,
    send: Callback<Request>,
    ask: Callback<Confirm>,
}

#[function_component(Members)]
fn members(props: &MembersProps) -> Html {
    let club = &props.club;
    let mine = club.role;
    // Highest role first, then by name.
    let mut list: Vec<&ClubMember> = club.members.iter().collect();
    list.sort_by(|a, b| b.role.cmp(&a.role).then_with(|| a.username.to_lowercase().cmp(&b.username.to_lowercase())));
    let online = list.iter().filter(|member| member.is_online).count();
    let any_actions = list.iter().any(|member| member.player_id != props.me && mine.can_change(member.role));

    let row = |member: &&ClubMember| {
        let member: &ClubMember = member;
        let is_me = member.player_id == props.me;
        let changeable = !is_me && mine.can_change(member.role);
        let name = member.username.clone();
        let confirm = |title: String, text: String, button: &'static str, action: ClubAction, done: String| {
            let ask = props.ask.clone();
            Callback::from(move |_: MouseEvent| {
                ask.emit(Confirm {
                    title: title.clone(),
                    text: text.clone(),
                    button,
                    request: Request { action: action.clone(), done: done.clone() },
                })
            })
        };
        let on_role = {
            let (send, id, name, current) = (props.send.clone(), member.player_id.clone(), name.clone(), member.role);
            Callback::from(move |event: Event| {
                let select: web_sys::HtmlSelectElement = event.target_unchecked_into();
                let role = ClubRole::from_wire(&select.value());
                // The control keeps showing what the server holds; it is
                // drawn again, with the new role, once the club is re-read.
                select.set_value(current.wire());
                if role != current {
                    send.emit(Request {
                        action: ClubAction::Role(id.clone(), role),
                        done: format!("{} is now a {}.", name, role.label().to_lowercase()),
                    });
                }
            })
        };
        html! {
            <tr key={member.player_id.clone()} data-testid="club-member" data-player={name.clone()}>
                <td data-label="Player">
                    <span class="cl-member-name">{&name}</span>
                    if is_me {
                        <span class="hh-tag">{"You"}</span>
                    }
                </td>
                <td data-label="Role">
                    if mine.is_owner() && !is_me {
                        <select key={member.role.wire()} class="form-input cl-role-pick" aria-label={format!("Role of {}", name)} disabled={props.busy} onchange={on_role}>
                            { for [ClubRole::Manager, ClubRole::Moderator, ClubRole::Member].into_iter().map(|role| html! {
                                <option value={role.wire()} selected={member.role == role}>{role.label()}</option>
                            }) }
                        </select>
                    } else {
                        {role_tag(member.role)}
                    }
                </td>
                <td data-label="Now">
                    <span class={classes!("cl-presence", member.is_online.then_some("online"))} data-testid="club-presence">
                        { if member.is_online { "Online" } else { "Offline" } }
                    </span>
                </td>
                if any_actions {
                    <td data-label="Actions" class="cl-actions">
                        if changeable {
                            <button type="button" class="btn btn-secondary cl-small" disabled={props.busy}
                                onclick={confirm(
                                    format!("Remove {} from the club?", name),
                                    format!("{} loses access to the club's games at once. Chips at a cash table go back to their bankroll through the normal settlement, and entries to events that have not started are released. They can ask to join again later.", name),
                                    "Remove",
                                    ClubAction::Remove(member.player_id.clone()),
                                    format!("{} was removed from the club.", name),
                                )}>
                                {"Remove"}<span class="sr-only">{format!(" {}", name)}</span>
                            </button>
                            <button type="button" class="btn btn-secondary cl-small" disabled={props.busy}
                                onclick={confirm(
                                    format!("Ban {} from the club?", name),
                                    format!("{} is removed and cannot ask to join or be invited again until a moderator lifts the ban. Chips at a cash table go back to their bankroll through the normal settlement.", name),
                                    "Ban",
                                    ClubAction::Ban(member.player_id.clone()),
                                    format!("{} was banned from the club.", name),
                                )}>
                                {"Ban"}<span class="sr-only">{format!(" {}", name)}</span>
                            </button>
                        }
                        if mine.is_owner() && !is_me {
                            <button type="button" class="btn btn-secondary cl-small" disabled={props.busy}
                                onclick={confirm(
                                    format!("Make {} the owner?", name),
                                    format!("{} becomes the owner of {} and you become a manager. Only the new owner can change roles, transfer the club again or archive it, and you cannot take this back yourself.", name, club.name),
                                    "Transfer ownership",
                                    ClubAction::Transfer(member.player_id.clone()),
                                    format!("{} is now the owner. You are a manager.", name),
                                )}>
                                {"Make owner"}<span class="sr-only">{format!(": {}", name)}</span>
                            </button>
                        }
                    </td>
                }
            </tr>
        }
    };

    html! {
        <section class="cl-card" aria-labelledby="club-members-title">
            <h2 id="club-members-title">{"Members"}</h2>
            <p class="sp-sub" data-testid="club-member-count">
                {format!(
                    "{} member{}, {} online now. Online means connected to a table or to notifications.",
                    list.len(), if list.len() == 1 { "" } else { "s" }, online
                )}
            </p>
            <div class="cl-table-wrap">
                <table class="cl-table">
                    <thead>
                        <tr>
                            <th scope="col">{"Player"}</th>
                            <th scope="col">{"Role"}</th>
                            <th scope="col">{"Now"}</th>
                            if any_actions {
                                <th scope="col">{"Actions"}</th>
                            }
                        </tr>
                    </thead>
                    <tbody>{ for list.iter().map(row) }</tbody>
                </table>
            </div>
            if mine.is_owner() {
                <p class="sp-sub">{"Managers create and close games, change the club's name, handle the join code and announce. Moderators invite, approve, remove and ban. Only you can change a manager or a moderator."}</p>
            } else if mine.can_moderate() {
                <p class="sp-sub">{"You can remove or ban members. Only the owner can change a manager or a moderator."}</p>
            }
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct StandingsProps {
    club: Rc<ClubLobby>,
    me: String,
}

#[function_component(Standings)]
fn standings(props: &StandingsProps) -> Html {
    let club = &props.club;
    let chips = |amount: f64| format::signed_chips(amount as i64);
    let count = |amount: f64| format::chips(amount as i64);
    let nobody_played = club.leaderboard.iter().all(|row| row.is_blank());
    html! {
        <section class="cl-card" aria-labelledby="club-standings-title">
            <h2 id="club-standings-title">{"Club standings"}</h2>
            <p class="sp-sub">{"Current members, ordered by chips won or lost in this club's games: cash-game result plus tournament result (prizes minus buy-ins). Club games do not count towards the public rankings."}</p>
            if nobody_played {
                <p class="sp-sub" data-testid="club-standings-empty">{"Nobody has finished a hand or a tournament in this club yet."}</p>
            } else {
                <div class="cl-table-wrap">
                    <table class="cl-table cl-standings" data-testid="club-standings">
                        <thead>
                            <tr>
                                <th scope="col">{"#"}</th>
                                <th scope="col">{"Player"}</th>
                                <th scope="col" class="num">{"Net chips"}</th>
                                <th scope="col" class="num">{"Cash hands"}</th>
                                <th scope="col" class="num">{"Hands won"}</th>
                                <th scope="col" class="num">{"Cash result"}</th>
                                <th scope="col" class="num">{"Tournaments"}</th>
                                <th scope="col" class="num">{"Won"}</th>
                                <th scope="col" class="num">{"Prizes"}</th>
                                <th scope="col" class="num">{"Tournament result"}</th>
                            </tr>
                        </thead>
                        <tbody>
                            { for club.leaderboard.iter().enumerate().map(|(index, row)| {
                                let name = row.username.clone().filter(|name| !name.is_empty())
                                    .or_else(|| club.name_of(&row.player_id).map(str::to_string))
                                    .unwrap_or_else(|| "A member".to_string());
                                html! {
                                    <tr key={row.player_id.clone()}>
                                        <td data-label="Place">{index + 1}</td>
                                        <td data-label="Player">
                                            {name}
                                            if row.player_id == props.me {
                                                <span class="hh-tag">{"You"}</span>
                                            }
                                        </td>
                                        <td data-label="Net chips (cash + tournaments)" class="num">{chips(row.net_chips)}</td>
                                        <td data-label="Cash hands played" class="num">{count(row.hands_played)}</td>
                                        <td data-label="Cash hands won" class="num">{count(row.hands_won)}</td>
                                        <td data-label="Cash result" class="num">{chips(row.cash_net)}</td>
                                        <td data-label="Tournaments played" class="num">{count(row.tournaments_played)}</td>
                                        <td data-label="Tournaments won" class="num">{count(row.tournaments_won)}</td>
                                        <td data-label="Tournament prizes" class="num">{count(row.tournament_prizes)}</td>
                                        <td data-label="Tournament result (prizes minus buy-ins)" class="num">{chips(row.tournament_net)}</td>
                                    </tr>
                                }
                            }) }
                        </tbody>
                    </table>
                </div>
            }
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct ModerationProps {
    club: Rc<ClubLobby>,
    busy: bool,
    send: Callback<Request>,
}

/// Invite a player found by name.
#[function_component(Invite)]
fn invite(props: &ModerationProps) -> Html {
    let query = use_state(String::new);
    let results = use_state(|| None::<Result<Vec<(String, String)>, String>>);
    let searching = use_state(|| false);

    let on_query = {
        let query = query.clone();
        Callback::from(move |value: String| query.set(value))
    };
    let on_submit = {
        let (query, results, searching) = (query.clone(), results.clone(), searching.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let text = query.trim().to_string();
            if text.is_empty() || *searching {
                return;
            }
            searching.set(true);
            let (results, searching) = (results.clone(), searching.clone());
            wasm_bindgen_futures::spawn_local(async move {
                results.set(Some(
                    club_service::search_players(&text).await.map_err(|error| club_service::failure_text(&error)),
                ));
                searching.set(false);
            });
        })
    };
    // Why someone found cannot be invited, from what the club already holds.
    let standing = |player_id: &str| -> Option<&'static str> {
        if props.club.members.iter().any(|member| member.player_id == player_id) {
            return Some("Already a member");
        }
        props.club.requests.iter().flatten().find(|entry| entry.player_id == player_id).map(|entry| match entry.state.as_str() {
            "invited" => "Already invited",
            "pending" => "Asked to join (see requests)",
            "banned" => "Banned (lift the ban first)",
            _ => "Already on the roster",
        })
    };

    html! {
        <section class="cl-card" aria-labelledby="club-invite-title">
            <h2 id="club-invite-title">{"Invite a player"}</h2>
            <p class="sp-sub">{"Search by username. The player gets an invitation and becomes a member when they accept. Players who blocked you, or whom you blocked, cannot be invited."}</p>
            <form class="cl-inline-form" onsubmit={on_submit} novalidate=true role="search">
                <FormField id="club-invite-search" label="Username" autocomplete="off" value={(*query).clone()} on_input={on_query} />
                <button type="submit" class="btn btn-secondary" id="club-invite-find" disabled={*searching}>
                    { if *searching { "Searching…" } else { "Search" } }
                </button>
            </form>
            { match &*results {
                None => html! {},
                Some(Err(error)) => html! { <p class="form-status failure" role="alert">{format!("Could not search: {}", error)}</p> },
                Some(Ok(found)) if found.is_empty() => html! { <p class="sp-sub" role="status" data-testid="club-invite-none">{"No player found by that name."}</p> },
                Some(Ok(found)) => html! {
                    <ul class="cl-list cl-compact" data-testid="club-invite-results">
                        { for found.iter().map(|(id, name)| {
                            let send = props.send.clone();
                            let (id, name) = (id.clone(), name.clone());
                            let label = name.clone();
                            let blocked = standing(&id);
                            let onclick = Callback::from(move |_: MouseEvent| send.emit(Request {
                                action: ClubAction::Invite(id.clone()),
                                done: format!("Invitation sent to {}.", name),
                            }));
                            html! {
                                <li class="cl-row" key={label.clone()} data-player={label.clone()}>
                                    <span class="cl-row-name">{&label}</span>
                                    <span class="cl-row-actions">
                                        if let Some(reason) = blocked {
                                            <span class="sp-sub">{reason}</span>
                                        } else {
                                            <button type="button" class="btn btn-primary cl-small" disabled={props.busy} {onclick}>
                                                {"Invite"}<span class="sr-only">{format!(" {}", label)}</span>
                                            </button>
                                        }
                                    </span>
                                </li>
                            }
                        }) }
                    </ul>
                },
            } }
        </section>
    }
}

/// Requests to join, outstanding invitations and bans.
#[function_component(Requests)]
fn requests(props: &ModerationProps) -> Html {
    let all: Vec<&ClubMember> = props.club.requests.iter().flatten().collect();
    let group = |state: &str| all.iter().copied().filter(|entry| entry.state == state).collect::<Vec<_>>();
    let button = |entry: &ClubMember, label: &'static str, primary: bool, action: ClubAction, done: String| {
        let send = props.send.clone();
        let onclick = Callback::from(move |_: MouseEvent| send.emit(Request { action: action.clone(), done: done.clone() }));
        html! {
            <button type="button" class={classes!("btn", if primary { "btn-primary" } else { "btn-secondary" }, "cl-small")} disabled={props.busy} {onclick}>
                {label}<span class="sr-only">{format!(": {}", entry.username)}</span>
            </button>
        }
    };
    let list = |title: &'static str, testid: &'static str, entries: Vec<&ClubMember>, actions: &dyn Fn(&ClubMember) -> Html| {
        if entries.is_empty() {
            return html! {};
        }
        html! {
            <>
                <h3>{title}</h3>
                <ul class="cl-list cl-compact" data-testid={testid}>
                    { for entries.iter().map(|entry| html! {
                        <li class="cl-row" key={entry.player_id.clone()} data-player={entry.username.clone()}>
                            <span class="cl-row-name">{&entry.username}</span>
                            <span class="sp-sub">{format!("since {}", when(entry.updated))}</span>
                            <span class="cl-row-actions">{actions(entry)}</span>
                        </li>
                    }) }
                </ul>
            </>
        }
    };
    let id = |entry: &ClubMember| entry.player_id.clone();
    html! {
        <section class="cl-card" aria-labelledby="club-requests-title">
            <h2 id="club-requests-title">{"Requests, invitations and bans"}</h2>
            if all.is_empty() {
                <p class="sp-sub" data-testid="club-requests-empty">{"Nobody is waiting to join, no invitation is outstanding and nobody is banned."}</p>
            }
            { list("Asked to join", "club-pending", group("pending"), &|entry| html! {
                <>
                    {button(entry, "Approve", true, ClubAction::Approve(id(entry)), format!("{} is now a member.", entry.username))}
                    {button(entry, "Reject", false, ClubAction::Reject(id(entry)), format!("The request of {} was rejected.", entry.username))}
                </>
            }) }
            { list("Invited, not answered yet", "club-invited", group("invited"), &|entry| {
                button(entry, "Withdraw invitation", false, ClubAction::Reject(id(entry)), format!("The invitation to {} was withdrawn.", entry.username))
            }) }
            { list("Banned", "club-banned", group("banned"), &|entry| {
                button(entry, "Lift ban", false, ClubAction::Unban(id(entry)), format!("The ban on {} was lifted. They are not a member: they need a new invitation or request.", entry.username))
            }) }
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct HistoryProps {
    club: Rc<ClubLobby>,
}

#[function_component(History)]
fn history(props: &HistoryProps) -> Html {
    let club = &props.club;
    let entries = club.history.clone().unwrap_or_default();
    let name = |id: &str| club.name_of(id).map(str::to_string).unwrap_or_else(|| "someone no longer on the roster".to_string());
    html! {
        <section class="cl-card" aria-labelledby="club-history-title">
            <h2 id="club-history-title">{"History"}</h2>
            <p class="sp-sub">{"The latest 100 actions in this club, newest first."}</p>
            <ol class="cl-history" data-testid="club-history">
                { for entries.iter().enumerate().map(|(index, entry)| {
                    let target = entry.target.as_deref().filter(|_| entry.targets_player()).map(&name);
                    html! {
                        <li key={index}>
                            <span class="sp-when">{when(entry.created)}</span>
                            <span>{format!("{} {}", name(&entry.actor), entry.describe(target.as_deref()))}</span>
                        </li>
                    }
                }) }
            </ol>
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct RoleProps {
    club: Rc<ClubLobby>,
    busy: bool,
    send: Callback<Request>,
    ask: Callback<Confirm>,
    accepted: u32,
}

/// Managers: name and description, the join code, announcements.
#[function_component(Settings)]
fn settings(props: &RoleProps) -> Html {
    let club = &props.club;
    let name = use_state(|| club.name.clone());
    let description = use_state(|| club.description.clone());
    let errors = use_state(std::collections::HashMap::<&'static str, String>::new);
    let announcement = use_state(String::new);
    let announce_error = use_state(|| None::<String>);
    let revealed = use_state(|| false);
    let copied = use_state(|| None::<bool>);
    let focus = use_focus_request();

    // Follow the club when it changes on the server; clear sent drafts.
    {
        let (name, description) = (name.clone(), description.clone());
        use_effect_with((club.name.clone(), club.description.clone()), move |(current_name, current_description)| {
            name.set(current_name.clone());
            description.set(current_description.clone());
        });
    }
    {
        let (announcement, copied) = (announcement.clone(), copied.clone());
        use_effect_with(props.accepted, move |_| {
            announcement.set(String::new());
            copied.set(None);
        });
    }
    // A new code is hidden again.
    {
        let revealed = revealed.clone();
        use_effect_with(club.join_code.clone(), move |_| revealed.set(false));
    }

    let edit = |state: UseStateHandle<String>| {
        let errors = errors.clone();
        Callback::from(move |value: String| {
            state.set(value);
            errors.set(Default::default());
        })
    };
    let on_save = {
        let (name, description, errors, focus, send) =
            (name.clone(), description.clone(), errors.clone(), focus.clone(), props.send.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let mut found = std::collections::HashMap::new();
            if let Err(text) = club_service::validate_name(&name) {
                found.insert("club-edit-name", text);
            }
            if let Err(text) = club_service::validate_description(&description) {
                found.insert("club-edit-description", text);
            }
            if !found.is_empty() {
                let first = if found.contains_key("club-edit-name") { "club-edit-name" } else { "club-edit-description" };
                errors.set(found);
                focus.set((focus.0.wrapping_add(1), Some(first)));
                return;
            }
            send.emit(Request {
                action: ClubAction::Update { name: (*name).clone(), description: (*description).clone() },
                done: "The club's name and description were saved.".to_string(),
            });
        })
    };
    let unchanged = name.trim() == club.name && description.trim() == club.description;

    let on_announcement = {
        let (announcement, announce_error) = (announcement.clone(), announce_error.clone());
        Callback::from(move |value: String| {
            announcement.set(value);
            announce_error.set(None);
        })
    };
    let on_announce = {
        let (announcement, announce_error, focus, send) =
            (announcement.clone(), announce_error.clone(), focus.clone(), props.send.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if let Err(text) = club_service::validate_message(&announcement) {
                announce_error.set(Some(text));
                focus.set((focus.0.wrapping_add(1), Some("club-announcement")));
                return;
            }
            send.emit(Request {
                action: ClubAction::Announce((*announcement).clone()),
                done: "Announcement sent to every member's notifications.".to_string(),
            });
        })
    };

    let on_reveal = {
        let revealed = revealed.clone();
        Callback::from(move |_: MouseEvent| revealed.set(!*revealed))
    };
    let on_copy = {
        let (copied, code) = (copied.clone(), club.join_code.clone());
        Callback::from(move |_: MouseEvent| {
            let Some(code) = code.clone() else { return };
            let copied = copied.clone();
            wasm_bindgen_futures::spawn_local(async move { copied.set(Some(copy_text(&code).await)) });
        })
    };
    let on_rotate = {
        let ask = props.ask.clone();
        Callback::from(move |_: MouseEvent| {
            ask.emit(Confirm {
                title: "Replace the join code?".to_string(),
                text: "The current code stops working at once, for everyone who has it. Requests already sent are not affected. You will need to hand out the new code.".to_string(),
                button: "Replace code",
                request: Request { action: ClubAction::RotateCode, done: "The join code was replaced. The old code no longer works.".to_string() },
            })
        })
    };

    html! {
        <section class="cl-card" aria-labelledby="club-settings-title">
            <h2 id="club-settings-title">{"Manage the club"}</h2>
            <div class="cl-grid">
                <form class="sp-form" onsubmit={on_save} novalidate=true>
                    <h3>{"Name and description"}</h3>
                    <FormField
                        id="club-edit-name"
                        label="Name"
                        autocomplete="off"
                        hint={format!("{} to {} characters.", club_service::NAME_MIN, club_service::NAME_MAX)}
                        maxlength={club_service::NAME_MAX}
                        value={(*name).clone()}
                        on_input={edit(name.clone())}
                        error={errors.get("club-edit-name").cloned()}
                        disabled={props.busy}
                        required=true
                    />
                    <TextArea
                        id="club-edit-description"
                        label="Description (optional)"
                        value={(*description).clone()}
                        on_input={edit(description.clone())}
                        max={club_service::DESCRIPTION_MAX}
                        rows={3}
                        error={errors.get("club-edit-description").cloned()}
                        disabled={props.busy}
                    />
                    <button type="submit" class="btn btn-secondary" id="club-save" disabled={props.busy || unchanged}>{"Save"}</button>
                </form>
                <div class="sp-form">
                    <h3>{"Join code"}</h3>
                    <p class="sp-sub">{"Anyone with this code can ask to join; a moderator still has to approve them. Share it privately, and replace it if it gets out."}</p>
                    { match &club.join_code {
                        Some(code) => html! {
                            <>
                                <p class="cl-code" data-testid="club-code" aria-label={ if *revealed { "Join code" } else { "Join code, hidden" } }>
                                    { if *revealed { code.clone() } else { "••••••••-••••-••••-••••-••••••••••••".to_string() } }
                                </p>
                                <div class="cl-row-actions">
                                    <button type="button" class="btn btn-secondary cl-small" id="club-code-reveal" onclick={on_reveal}
                                        aria-pressed={if *revealed { "true" } else { "false" }}>
                                        { if *revealed { "Hide code" } else { "Show code" } }
                                    </button>
                                    <button type="button" class="btn btn-secondary cl-small" id="club-code-copy" onclick={on_copy}>{"Copy code"}</button>
                                    <button type="button" class="btn btn-secondary cl-small" id="club-code-rotate" onclick={on_rotate} disabled={props.busy}>{"Replace code"}</button>
                                </div>
                                { match *copied {
                                    Some(true) => html! { <p class="form-status success" role="status" id="club-code-note">{"Code copied."}</p> },
                                    Some(false) => html! { <p class="form-status failure" role="alert" id="club-code-note">{"This browser did not allow copying. Show the code and copy it by hand."}</p> },
                                    None => html! {},
                                } }
                            </>
                        },
                        None => html! { <p class="sp-sub">{"The server did not send a join code."}</p> },
                    } }
                </div>
            </div>
            <form class="sp-form" onsubmit={on_announce} novalidate=true>
                <h3>{"Announce to all members"}</h3>
                <TextArea
                    id="club-announcement"
                    label="Announcement"
                    value={(*announcement).clone()}
                    on_input={on_announcement}
                    max={club_service::MESSAGE_MAX}
                    rows={3}
                    error={(*announce_error).clone()}
                    disabled={props.busy}
                    hint={"Shown as plain text in each member's notifications, unless they turned announcements off.".to_string()}
                />
                <button type="submit" class="btn btn-secondary" id="club-announce" disabled={props.busy}>{"Send announcement"}</button>
            </form>
        </section>
    }
}

/// Put text on the clipboard; false when the browser refuses.
async fn copy_text(text: &str) -> bool {
    let clipboard = web_sys::window()
        .and_then(|window| js_sys::Reflect::get(&window, &"navigator".into()).ok())
        .and_then(|navigator| js_sys::Reflect::get(&navigator, &"clipboard".into()).ok())
        .filter(|clipboard| clipboard.is_object());
    let Some(clipboard) = clipboard else { return false };
    let promise = js_sys::Reflect::get(&clipboard, &"writeText".into())
        .ok()
        .and_then(|write| wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(write).ok())
        .and_then(|write| write.call1(&clipboard, &text.into()).ok())
        .and_then(|promise| wasm_bindgen::JsCast::dyn_into::<js_sys::Promise>(promise).ok());
    match promise {
        Some(promise) => wasm_bindgen_futures::JsFuture::from(promise).await.is_ok(),
        None => false,
    }
}

/// Every member: report the club to platform staff, leave; the owner: archive.
#[function_component(Membership)]
fn membership(props: &RoleProps) -> Html {
    let club = &props.club;
    let report = use_state(String::new);
    let report_error = use_state(|| None::<String>);
    let focus = use_focus_request();
    {
        let report = report.clone();
        use_effect_with(props.accepted, move |_| report.set(String::new()));
    }
    let on_report = {
        let (report, report_error) = (report.clone(), report_error.clone());
        Callback::from(move |value: String| {
            report.set(value);
            report_error.set(None);
        })
    };
    let on_send = {
        let (report, report_error, focus, send) = (report.clone(), report_error.clone(), focus.clone(), props.send.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if let Err(text) = club_service::validate_message(&report) {
                report_error.set(Some(text));
                focus.set((focus.0.wrapping_add(1), Some("club-report")));
                return;
            }
            send.emit(Request {
                action: ClubAction::Report((*report).clone()),
                done: "Report sent to platform staff. The club's owner and managers cannot see it.".to_string(),
            });
        })
    };
    let on_leave = {
        let (ask, name) = (props.ask.clone(), club.name.clone());
        Callback::from(move |_: MouseEvent| {
            ask.emit(Confirm {
                title: format!("Leave {}?", name),
                text: "You lose access to the club's games at once. Chips you have at one of its cash tables go back to your bankroll through the normal settlement, and entries to events that have not started are released. To come back you need a new invitation or request.".to_string(),
                button: "Leave club",
                request: Request { action: ClubAction::Leave, done: format!("You left {}.", name) },
            })
        })
    };
    let on_archive = {
        let (ask, name) = (props.ask.clone(), club.name.clone());
        Callback::from(move |_: MouseEvent| {
            ask.emit(Confirm {
                title: format!("Archive {} for good?", name),
                text: "The club closes for every member and cannot be opened or restored afterwards. Close every game first: the server refuses to archive a club that still has an open table or tournament.".to_string(),
                button: "Archive club",
                request: Request { action: ClubAction::Archive, done: format!("{} was archived.", name) },
            })
        })
    };
    let open_games = club.tables.len() + club.tournaments.iter().filter(|event| {
        !matches!(event.get("status").and_then(serde_json::Value::as_str), Some("finished" | "cancelled" | "canceled" | "completed"))
    }).count();

    html! {
        <section class="cl-card" aria-labelledby="club-membership-title">
            <h2 id="club-membership-title">{"Your membership"}</h2>
            <form class="sp-form" onsubmit={on_send} novalidate=true>
                <h3>{"Report this club"}</h3>
                <TextArea
                    id="club-report"
                    label="What should platform staff look at?"
                    value={(*report).clone()}
                    on_input={on_report}
                    max={club_service::MESSAGE_MAX}
                    rows={3}
                    error={(*report_error).clone()}
                    disabled={props.busy}
                    hint={"Goes privately to Primo Poker staff, not to the club. At least 3 characters; up to 10 reports in 24 hours.".to_string()}
                />
                <button type="submit" class="btn btn-secondary" id="club-report-send" disabled={props.busy}>{"Send report"}</button>
            </form>
            if club.role.is_owner() {
                <div class="sp-form">
                    <h3>{"Leave or archive"}</h3>
                    <p class="sp-sub" data-testid="club-owner-leave">{"The owner cannot leave. Make another member the owner first (in the members list); you then become a manager and can leave."}</p>
                    <p class="sp-sub">
                        { if open_games > 0 {
                            "Archiving closes the club for everyone, permanently. Close every game first: this club still lists open games."
                        } else {
                            "Archiving closes the club for everyone, permanently."
                        } }
                    </p>
                    <p><button type="button" class="btn btn-danger" id="club-archive" disabled={props.busy} onclick={on_archive}>{"Archive club"}</button></p>
                </div>
            } else {
                <div class="sp-form">
                    <h3>{"Leave"}</h3>
                    <p><button type="button" class="btn btn-danger" id="club-leave" disabled={props.busy} onclick={on_leave}>{"Leave club"}</button></p>
                </div>
            }
        </section>
    }
}
