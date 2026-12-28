// `/support/:id`: one case with its messages, a reply box, and reopening
// for a resolved case.
use yew::prelude::*;
use yew_router::prelude::*;

use super::{describe, thread, TextArea};
use crate::services::support_service::{self, Case, CaseAction};
use crate::types::AppRoute;
use crate::utils::validation;

#[derive(Clone, PartialEq)]
pub(super) enum Loaded {
    Loading,
    Missing,
    Failed(String),
    Ready(Box<Case>),
}

/// Told to the player when the case changed under their draft (409).
pub(super) const STALE_NOTICE: &str =
    "This case changed while you were writing, so nothing was sent. It has been reloaded: read the latest messages, then send again. Your text is still in the box.";

#[derive(Properties, PartialEq)]
pub struct SupportCaseProps {
    pub id: String,
}

#[function_component(SupportCasePage)]
pub fn support_case_page(props: &SupportCaseProps) -> Html {
    let loaded = use_state(|| Loaded::Loading);
    let attempt = use_state(|| 0u32);
    let draft = use_state(String::new);
    let error = use_state(|| None::<String>);
    let notice = use_state(|| None::<String>);
    let sending = use_state(|| false);

    {
        let loaded = loaded.clone();
        use_effect_with((props.id.clone(), *attempt), move |(id, attempt)| {
            let id = id.clone();
            // A reload after sending keeps the thread on screen meanwhile.
            if *attempt == 0 {
                loaded.set(Loaded::Loading);
            }
            wasm_bindgen_futures::spawn_local(async move {
                loaded.set(match support_service::get_case(&id).await {
                    Ok(Some(case)) => Loaded::Ready(Box::new(case)),
                    Ok(None) => Loaded::Missing,
                    Err(error) => Loaded::Failed(describe(&error)),
                });
            });
        });
    }

    let on_retry = {
        let attempt = attempt.clone();
        Callback::from(move |_: MouseEvent| attempt.set(*attempt + 1))
    };
    let on_draft = {
        let (draft, error) = (draft.clone(), error.clone());
        Callback::from(move |text: String| {
            draft.set(text);
            error.set(None);
        })
    };
    let send = {
        let (loaded, draft, error, notice, sending, attempt) =
            (loaded.clone(), draft.clone(), error.clone(), notice.clone(), sending.clone(), attempt.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let Loaded::Ready(case) = &*loaded else { return };
            if *sending {
                return;
            }
            if let Err(message) = validation::validate_case_message(&draft) {
                error.set(Some(message));
                return;
            }
            let action = if case.is_resolved() { CaseAction::Reopen } else { CaseAction::Reply };
            let (id, revision, text) = (case.id.clone(), case.revision, (*draft).clone());
            sending.set(true);
            notice.set(None);
            let (draft, error, notice, sending, attempt) =
                (draft.clone(), error.clone(), notice.clone(), sending.clone(), attempt.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::update_case(&id, revision, action, &text).await {
                    Ok(_) => {
                        error.set(None);
                        draft.set(String::new());
                        notice.set(Some(match action {
                            CaseAction::Reply => "Reply sent.".to_string(),
                            CaseAction::Reopen => "Case reopened.".to_string(),
                        }));
                        attempt.set(*attempt + 1);
                    }
                    Err(failure) if support_service::is_stale(&failure) => {
                        // Keep the draft; show what changed.
                        error.set(Some(super::case::STALE_NOTICE.to_string()));
                        attempt.set(*attempt + 1);
                    }
                    Err(failure) => error.set(Some(describe(&failure))),
                }
                sending.set(false);
            });
        })
    };

    let body = match &*loaded {
        Loaded::Loading => html! {
            <div class="sp-state-box" role="status">
                <div class="spinner" aria-hidden="true"></div>
                <p>{"Loading the case…"}</p>
            </div>
        },
        Loaded::Missing => html! {
            <div class="sp-state-box" data-testid="case-missing">
                <h1>{"Case not found"}</h1>
                <p>{"There is no case of yours with this address."}</p>
                <Link<AppRoute> to={AppRoute::Support} classes="btn btn-primary">{"Back to my cases"}</Link<AppRoute>>
            </div>
        },
        Loaded::Failed(message) => html! {
            <div class="sp-state-box" role="alert">
                <p>{format!("Could not load this case: {}", message)}</p>
                <button type="button" class="btn btn-secondary" onclick={on_retry.clone()}>{"Try again"}</button>
            </div>
        },
        Loaded::Ready(case) => {
            let resolved = case.is_resolved();
            html! {
                <>
                    <header class="sp-header">
                        <div>
                            <h1 class="sp-subject">{&case.subject}</h1>
                        </div>
                        <button type="button" class="btn btn-secondary" id="case-refresh" onclick={on_retry.clone()}>{"Refresh"}</button>
                    </header>
                    {thread(case)}
                    if let Some(notice) = &*notice {
                        <p class="form-status success" role="status" data-testid="case-notice">{notice}</p>
                    }
                    <form class="sp-reply" onsubmit={send} novalidate=true>
                        if resolved {
                            <p class="sp-sub">{"This case is resolved. If the matter is not settled, say why and reopen it."}</p>
                        }
                        <TextArea
                            id="case-reply"
                            label={ if resolved { "Why should this case be reopened?" } else { "Reply" } }
                            value={(*draft).clone()}
                            on_input={on_draft}
                            max={validation::CASE_MESSAGE_MAX}
                            rows={4}
                            error={(*error).clone()}
                            disabled={*sending}
                        />
                        <button type="submit" class="btn btn-primary" id="case-send" disabled={*sending}>
                            { match (*sending, resolved) {
                                (true, _) => "Sending…",
                                (false, true) => "Reopen case",
                                (false, false) => "Send reply",
                            } }
                        </button>
                    </form>
                </>
            }
        }
    };

    html! {
        <div class="sp-page sp-case">
            <Link<AppRoute> to={AppRoute::Support} classes="sp-back">{"← My cases"}</Link<AppRoute>>
            {body}
        </div>
    }
}
