// Support: the signed-in player's cases (`/support`, `/support/new`,
// `/support/:id`), the signed-out appeal (`/appeal`) and password recovery
// (`/forgot-password`, `/reset-password`). Data comes from
// `services::support_service`.
use web_sys::HtmlTextAreaElement;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::auth::NETWORK_DOWN_MESSAGE;
use crate::services::support_service::{self, Case};
use crate::types::{AppRoute, PokerError};
use crate::utils::format;

mod appeal;
mod case;
mod new;
mod recovery;

pub use appeal::AppealPage;
pub use case::SupportCasePage;
pub use new::{SupportNewPage, RETURN_QUERY_KEY};
pub use recovery::{ForgotPasswordPage, ResetPasswordPage};

fn describe(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::AuthenticationError(_) => "Your session has ended. Please sign in again.".to_string(),
        PokerError::GameError(message) => message.clone(),
        _ => "The server sent a reply this page did not understand.".to_string(),
    }
}

fn when(millis: f64) -> String {
    format::timestamp(&support_service::millis_text(millis))
}

fn state_tag(state: &str) -> Html {
    html! {
        <span class={classes!("sp-state", (state == "resolved").then_some("resolved"))}>
            {support_service::state_label(state)}
        </span>
    }
}

#[derive(Properties, PartialEq)]
pub(crate) struct TextAreaProps {
    pub id: &'static str,
    pub label: &'static str,
    pub value: String,
    pub on_input: Callback<String>,
    pub max: usize,
    #[prop_or(5)]
    pub rows: u32,
    #[prop_or_default]
    pub error: Option<String>,
    #[prop_or_default]
    pub disabled: bool,
    #[prop_or_default]
    pub hint: Option<String>,
}

/// A labelled multi-line field with a character counter. Text past the
/// limit can be typed (so a paste is not silently cut) but is flagged.
#[function_component(TextArea)]
pub(crate) fn text_area(props: &TextAreaProps) -> Html {
    let oninput = {
        let on_input = props.on_input.clone();
        Callback::from(move |event: InputEvent| {
            let area: HtmlTextAreaElement = event.target_unchecked_into();
            on_input.emit(area.value());
        })
    };
    let used = props.value.trim().chars().count();
    let over = used > props.max;
    let counter_id = format!("{}-count", props.id);
    let error_id = format!("{}-error", props.id);
    let described_by = match &props.error {
        Some(_) => format!("{} {}", error_id, counter_id),
        None => counter_id.clone(),
    };
    html! {
        <div class="form-group">
            <label for={props.id} class="form-label">{props.label}</label>
            <textarea
                id={props.id}
                class={classes!("form-input", "form-textarea", props.error.is_some().then_some("error"))}
                rows={props.rows.to_string()}
                value={props.value.clone()}
                {oninput}
                disabled={props.disabled}
                aria-invalid={props.error.is_some().then_some("true")}
                aria-describedby={described_by}
            />
            <p class={classes!("field-hint", "sp-counter", over.then_some("over"))} id={counter_id}>
                if let Some(hint) = &props.hint {
                    <span>{hint}{" "}</span>
                }
                <span data-testid={format!("{}-count", props.id)}>
                    {format!("{} of {} characters", format::chips(used as i64), format::chips(props.max as i64))}
                </span>
            </p>
            if let Some(error) = &props.error {
                <p class="error-text" id={error_id} role="alert">{error}</p>
            }
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct ReportedPlayerProps {
    id: String,
    /// The hand attached to the report, which names its players.
    #[prop_or_default]
    game: Option<String>,
}

/// The name of the player a report is about. The case only holds the
/// player's id; the name comes from the public profile or, for a player
/// without one, from the attached hand.
#[function_component(ReportedPlayer)]
fn reported_player(props: &ReportedPlayerProps) -> Html {
    let name = use_state(|| None::<Option<String>>);
    {
        let name = name.clone();
        use_effect_with((props.id.clone(), props.game.clone()), move |(id, game)| {
            let (id, game) = (id.clone(), game.clone());
            name.set(None);
            wasm_bindgen_futures::spawn_local(async move {
                let mut found = new::profile_name(&id).await;
                if let (None, Some(game)) = (&found, game) {
                    let hand = crate::services::history_service::fetch_hand(&game).await.ok().flatten();
                    found = hand.and_then(|hand| hand.recorded_names().get(&id).cloned());
                }
                name.set(Some(found));
            });
        });
    }
    match &*name {
        None => html! { <span class="sp-sub">{"Looking up the name…"}</span> },
        Some(Some(name)) => html! { {name} },
        Some(None) => html! { {"A player whose name could not be looked up"} },
    }
}

/// The facts and the messages of a case, oldest first.
pub(crate) fn thread(case: &Case) -> Html {
    html! {
        <>
            <dl class="sp-facts">
                <div><dt>{"Type"}</dt><dd>{support_service::kind_label(&case.kind)}</dd></div>
                <div><dt>{"Status"}</dt><dd data-testid="case-state">{state_tag(&case.state)}</dd></div>
                <div><dt>{"Opened"}</dt><dd>{when(case.created)}</dd></div>
                <div><dt>{"Last update"}</dt><dd>{when(case.updated)}</dd></div>
                if let Some(target) = case.target.clone().filter(|target| !target.trim().is_empty()) {
                    <div>
                        <dt>{"Reported player"}</dt>
                        <dd data-testid="case-reported"><ReportedPlayer id={target} game={case.game.clone()} /></dd>
                    </div>
                }
                if let Some(game) = &case.game {
                    <div>
                        <dt>{"About hand"}</dt>
                        <dd><Link<AppRoute> to={AppRoute::Hand { game_id: game.clone() }}>{"View the hand"}</Link<AppRoute>></dd>
                    </div>
                }
            </dl>
            <ol class="sp-thread" aria-label="Messages, oldest first">
                { for case.events.iter().map(|event| {
                    let from_support = event.from_support();
                    // The state an event left the case in, when it changed it.
                    let change = match (event.revision, event.state.as_str()) {
                        (1, _) => None,
                        (_, "resolved") => Some("Resolved the case"),
                        _ => None,
                    };
                    html! {
                        <li
                            key={event.revision}
                            class={classes!("sp-event", if from_support { "support" } else { "mine" })}
                            data-testid="case-event"
                        >
                            <p class="sp-event-head">
                                <span class="sp-author">{ if from_support { "Support" } else { "You" } }</span>
                                <span class="sp-when">{when(event.created)}</span>
                                if let Some(change) = change {
                                    <span class="sp-change">{change}</span>
                                }
                            </p>
                            <p class="sp-message">{&event.message}</p>
                        </li>
                    }
                }) }
            </ol>
        </>
    }
}

#[derive(Clone, PartialEq)]
enum ListState {
    Loading,
    Ready,
    LoadingMore,
    Failed(String),
    MoreFailed(String),
}

/// `/support`: the signed-in player's cases, most recently updated first.
#[function_component(SupportPage)]
pub fn support_page() -> Html {
    let cases = use_state(Vec::<Case>::new);
    let has_more = use_state(|| false);
    // Where the server says the next page starts.
    let next_offset = use_state(|| None::<u32>);
    let state = use_state(|| ListState::Loading);

    let load = {
        let (cases, has_more, state, next_offset) = (cases.clone(), has_more.clone(), state.clone(), next_offset.clone());
        move |offset: u32| {
            let (cases, has_more, state, next_offset) = (cases.clone(), has_more.clone(), state.clone(), next_offset.clone());
            let first = offset == 0;
            state.set(if first { ListState::Loading } else { ListState::LoadingMore });
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::list_cases(offset).await {
                    Ok(page) => {
                        let mut all = if first { Vec::new() } else { (*cases).clone() };
                        for case in page.cases {
                            if !all.iter().any(|known| known.id == case.id) {
                                all.push(case);
                            }
                        }
                        cases.set(all);
                        has_more.set(page.has_more);
                        next_offset.set(page.next_offset);
                        state.set(ListState::Ready);
                    }
                    Err(error) => state.set(if first {
                        ListState::Failed(describe(&error))
                    } else {
                        ListState::MoreFailed(describe(&error))
                    }),
                }
            });
        }
    };
    {
        let load = load.clone();
        use_effect_with((), move |_| load(0));
    }
    let on_retry = {
        let load = load.clone();
        Callback::from(move |_: MouseEvent| load(0))
    };
    let on_more = {
        let (load, cases, next_offset) = (load.clone(), cases.clone(), next_offset.clone());
        Callback::from(move |_: MouseEvent| {
            // The server's `nextOffset`; rows already shown are skipped when
            // a case moved between the two requests.
            load((*next_offset).unwrap_or(cases.len() as u32))
        })
    };

    html! {
        <div class="sp-page">
            <header class="sp-header">
                <div>
                    <h1>{"Support"}</h1>
                    <p class="sp-sub">{"Your help requests, player reports and appeals, most recently updated first. Support staff answer here."}</p>
                </div>
                <Link<AppRoute> to={AppRoute::SupportNew} classes="btn btn-primary" >{"New case"}</Link<AppRoute>>
            </header>
            { match &*state {
                ListState::Loading => html! {
                    <div class="sp-state-box" role="status">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Loading your cases…"}</p>
                    </div>
                },
                ListState::Failed(error) => html! {
                    <div class="sp-state-box" role="alert">
                        <p>{format!("Could not load your cases: {}", error)}</p>
                        <button type="button" class="btn btn-secondary" onclick={on_retry}>{"Try again"}</button>
                    </div>
                },
                _ if cases.is_empty() => html! {
                    <div class="sp-state-box" data-testid="cases-empty">
                        <p>{"You have no cases."}</p>
                        <p class="sp-sub">{"Ask for help, report a player or appeal a decision with New case."}</p>
                    </div>
                },
                _ => html! {
                    <>
                        <ul class="sp-list">
                            { for cases.iter().map(|case| html! {
                                <li key={case.id.clone()}>
                                    <Link<AppRoute> to={AppRoute::SupportCase { id: case.id.clone() }} classes="sp-row">
                                        <span class="sp-row-subject">{&case.subject}</span>
                                        <span class="sp-row-meta">
                                            {state_tag(&case.state)}
                                            <span class="sp-kind">{support_service::kind_label(&case.kind)}</span>
                                            <span class="sp-when">{format!("Updated {}", when(case.updated))}</span>
                                        </span>
                                    </Link<AppRoute>>
                                </li>
                            }) }
                        </ul>
                        <div class="sp-more">
                            <p class="sp-sub" role="status">
                                { match (cases.len(), *has_more) {
                                    (1, false) => "1 case".to_string(),
                                    (count, false) => format!("{} cases", count),
                                    (count, true) => format!("Showing the {} most recently updated cases", count),
                                } }
                            </p>
                            if let ListState::MoreFailed(error) = &*state {
                                <p class="error-text" role="alert">{format!("Could not load more cases: {}", error)}</p>
                            }
                            if *has_more {
                                <button type="button" class="btn btn-secondary" id="cases-more" onclick={on_more}
                                    disabled={*state == ListState::LoadingMore}>
                                    { if *state == ListState::LoadingMore { "Loading…" } else { "Load more" } }
                                </button>
                            }
                        </div>
                    </>
                },
            } }
        </div>
    }
}
