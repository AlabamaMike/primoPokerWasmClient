// `/appeal`: appeal a suspension or ban without signing in.
//
// A restricted player cannot sign in, so the server takes the username and
// password with every appeal request instead and never creates a session.
// The password lives only in this page's memory while it is open. The id of
// the appeal is remembered for this browser tab (sessionStorage), so the
// player can come back to it; the id alone opens nothing.
use gloo_storage::{SessionStorage, Storage};
use serde::{Deserialize, Serialize};
use yew::prelude::*;
use yew_router::prelude::*;

use super::case::STALE_NOTICE;
use super::{describe, thread, TextArea};
use crate::components::auth::{use_focus_request, FormField};
use crate::services::api;
use crate::services::support_service::{self, AppealLogin, Case};
use crate::types::{AppRoute, PokerError};
use crate::utils::validation;

const APPEAL_KEY: &str = "primo_poker_appeal";

/// What is remembered about an appeal sent from this tab. No password.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Remembered {
    username: String,
    id: String,
}

fn remembered() -> Option<Remembered> {
    SessionStorage::get::<Remembered>(APPEAL_KEY).ok()
}

fn failure_text(error: &PokerError) -> String {
    if support_service::is_refused_login(error) {
        "The username or password was not accepted. Use your username here, not your email address.".to_string()
    } else if support_service::is_daily_limit(error) {
        "This account has opened 10 cases in the last 24 hours, which is the limit. Reply on the appeal you already sent, or try again tomorrow.".to_string()
    } else {
        match describe(error).as_str() {
            "Invalid case" => "The server did not accept this appeal. Check the subject and message.".to_string(),
            other => other.to_string(),
        }
    }
}

#[function_component(AppealPage)]
pub fn appeal_page() -> Html {
    let known = use_state(remembered);
    let signed_in = api::access_token().is_some();
    let username = use_state(|| known.as_ref().map(|known| known.username.clone()).unwrap_or_default());
    let password = use_state(String::new);
    // `true`: look at an appeal already sent instead of writing a new one.
    let existing = use_state(|| known.is_some());
    let appeal_id = use_state(|| known.as_ref().map(|known| known.id.clone()).unwrap_or_default());
    let subject = use_state(String::new);
    let message = use_state(String::new);
    let errors = use_state(std::collections::HashMap::<&'static str, String>::new);
    let failure = use_state(|| None::<String>);
    let busy = use_state(|| false);
    // The open appeal, with the credentials that opened it (memory only).
    let open = use_state(|| None::<(AppealLogin, Case)>);
    let reply = use_state(String::new);
    let reply_error = use_state(|| None::<String>);
    let notice = use_state(|| None::<String>);
    let focus = use_focus_request();

    let field = |state: UseStateHandle<String>, key: &'static str| {
        let (errors, failure) = (errors.clone(), failure.clone());
        Callback::from(move |text: String| {
            state.set(text);
            if errors.contains_key(key) {
                let mut remaining = (*errors).clone();
                remaining.remove(key);
                errors.set(remaining);
            }
            failure.set(None);
        })
    };
    let choose = |value: bool| {
        let (existing, errors, failure) = (existing.clone(), errors.clone(), failure.clone());
        Callback::from(move |_: MouseEvent| {
            existing.set(value);
            errors.set(Default::default());
            failure.set(None);
        })
    };

    let on_submit = {
        let (username, password, existing, appeal_id, subject, message) =
            (username.clone(), password.clone(), existing.clone(), appeal_id.clone(), subject.clone(), message.clone());
        let (errors, failure, busy, open, known, focus, notice) =
            (errors.clone(), failure.clone(), busy.clone(), open.clone(), known.clone(), focus.clone(), notice.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *busy {
                return;
            }
            let mut found = std::collections::HashMap::new();
            if username.trim().is_empty() {
                found.insert("appeal-username", "Enter your username".to_string());
            } else if username.contains('@') {
                found.insert("appeal-username", "Use your username here, not your email address".to_string());
            }
            if password.is_empty() {
                found.insert("appeal-password", "Enter your password".to_string());
            }
            let id = appeal_id.trim().to_lowercase();
            if *existing {
                if uuid::Uuid::parse_str(&id).is_err() {
                    found.insert("appeal-id", "Enter the appeal reference you were shown when you sent it".to_string());
                }
            } else {
                if let Err(text) = validation::validate_case_subject(&subject) {
                    found.insert("appeal-subject", text);
                }
                if let Err(text) = validation::validate_case_message(&message) {
                    found.insert("appeal-message", text);
                }
            }
            if !found.is_empty() {
                let first = ["appeal-username", "appeal-password", "appeal-id", "appeal-subject", "appeal-message"]
                    .into_iter()
                    .find(|id| found.contains_key(id));
                errors.set(found);
                focus.set((focus.0.wrapping_add(1), first));
                return;
            }
            let login = AppealLogin { username: username.trim().to_string(), password: (*password).clone() };
            let (is_existing, subject, message) = (*existing, (*subject).clone(), (*message).clone());
            busy.set(true);
            failure.set(None);
            let (failure, busy, open, known, password, notice) =
                (failure.clone(), busy.clone(), open.clone(), known.clone(), password.clone(), notice.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let id = if is_existing {
                    Ok(id)
                } else {
                    support_service::appeal_open(&login, &subject, &message).await.map(|receipt| receipt.id)
                };
                let outcome = match id {
                    Ok(id) => support_service::appeal_read(&login, &id).await.map(|case| (id, case)),
                    Err(error) => Err(error),
                };
                match outcome {
                    Ok((id, Some(case))) => {
                        let record = Remembered { username: login.username.clone(), id };
                        let _ = SessionStorage::set(APPEAL_KEY, &record);
                        known.set(Some(record));
                        notice.set((!is_existing).then(|| "Appeal sent.".to_string()));
                        // The form's copy of the password is no longer needed.
                        password.set(String::new());
                        open.set(Some((login, case)));
                    }
                    Ok((_, None)) => failure.set(Some(
                        "There is no appeal with this reference for this account.".to_string(),
                    )),
                    Err(error) => failure.set(Some(failure_text(&error))),
                }
                busy.set(false);
            });
        })
    };

    let reload = {
        let (open, reply_error) = (open.clone(), reply_error.clone());
        move |keep_error: bool| {
            let Some((login, case)) = (*open).clone() else { return };
            let (open, reply_error) = (open.clone(), reply_error.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::appeal_read(&login, &case.id).await {
                    Ok(Some(fresh)) => open.set(Some((login, fresh))),
                    Ok(None) => {}
                    Err(error) if !keep_error => reply_error.set(Some(failure_text(&error))),
                    Err(_) => {}
                }
            });
        }
    };
    let on_refresh = {
        let reload = reload.clone();
        Callback::from(move |_: MouseEvent| reload(false))
    };
    let on_close = {
        let (open, reply, reply_error, notice, existing, appeal_id, known) =
            (open.clone(), reply.clone(), reply_error.clone(), notice.clone(), existing.clone(), appeal_id.clone(), known.clone());
        Callback::from(move |_: MouseEvent| {
            // Dropping the state drops the password with it.
            open.set(None);
            reply.set(String::new());
            reply_error.set(None);
            notice.set(None);
            existing.set(true);
            if let Some(known) = &*known {
                appeal_id.set(known.id.clone());
            }
        })
    };
    let on_reply_input = {
        let (reply, reply_error) = (reply.clone(), reply_error.clone());
        Callback::from(move |text: String| {
            reply.set(text);
            reply_error.set(None);
        })
    };
    let on_reply = {
        let (open, reply, reply_error, busy, notice, reload) =
            (open.clone(), reply.clone(), reply_error.clone(), busy.clone(), notice.clone(), reload.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let Some((login, case)) = (*open).clone() else { return };
            if *busy {
                return;
            }
            if let Err(text) = validation::validate_case_message(&reply) {
                reply_error.set(Some(text));
                return;
            }
            busy.set(true);
            notice.set(None);
            let text = (*reply).clone();
            let (reply, reply_error, busy, notice, reload) =
                (reply.clone(), reply_error.clone(), busy.clone(), notice.clone(), reload.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::appeal_reply(&login, &case.id, case.revision, &text).await {
                    Ok(_) => {
                        reply_error.set(None);
                        reply.set(String::new());
                        notice.set(Some("Reply sent.".to_string()));
                        reload(false);
                    }
                    Err(error) if support_service::is_stale(&error) => {
                        reply_error.set(Some(STALE_NOTICE.to_string()));
                        reload(true);
                    }
                    Err(error) => reply_error.set(Some(failure_text(&error))),
                }
                busy.set(false);
            });
        })
    };

    let body = match &*open {
        Some((login, case)) => html! {
            <>
                <header class="sp-header">
                    <div>
                        <h1 class="sp-subject">{&case.subject}</h1>
                        <p class="sp-sub">{format!("Appeal for the account {}", login.username)}</p>
                    </div>
                    <button type="button" class="btn btn-secondary" id="appeal-refresh" onclick={on_refresh}>{"Refresh"}</button>
                </header>
                <div class="sp-reference" data-testid="appeal-reference">
                    <p>
                        {"Your appeal reference: "}<code>{&case.id}</code>
                    </p>
                    <p class="sp-sub">
                        {"Keep it. This tab remembers it until you close it; on another device, or later, you need the reference and your username and password to read the answer. Nobody is signed in by this page, and your password is not stored."}
                    </p>
                </div>
                {thread(case)}
                if let Some(notice) = &*notice {
                    <p class="form-status success" role="status" data-testid="appeal-notice">{notice}</p>
                }
                if case.is_resolved() {
                    <p class="sp-sub" data-testid="appeal-resolved">
                        {"This appeal is resolved and takes no more replies here. If you can sign in again, you can reopen it under Support."}
                    </p>
                } else {
                    <form class="sp-reply" onsubmit={on_reply} novalidate=true>
                        <TextArea
                            id="appeal-reply"
                            label="Add to your appeal"
                            value={(*reply).clone()}
                            on_input={on_reply_input}
                            max={validation::CASE_MESSAGE_MAX}
                            rows={4}
                            error={(*reply_error).clone()}
                            disabled={*busy}
                        />
                        <button type="submit" class="btn btn-primary" id="appeal-send-reply" disabled={*busy}>
                            { if *busy { "Sending…" } else { "Send reply" } }
                        </button>
                    </form>
                }
                <p class="sp-actions">
                    <button type="button" class="btn btn-secondary" id="appeal-close" onclick={on_close}>{"Close this appeal"}</button>
                    <Link<AppRoute> to={AppRoute::Login} classes="btn-link">{"Back to sign in"}</Link<AppRoute>>
                </p>
            </>
        },
        None => html! {
            <>
                <h1>{"Appeal a suspension or ban"}</h1>
                <p class="sp-sub">
                    {"If staff have suspended or banned your account you cannot sign in, but you can still ask them to look again. Your username and password prove the account is yours; they are sent with the appeal, are not stored in this browser, and do not sign you in."}
                </p>
                if signed_in {
                    <p class="notice-banner" role="note">
                        {"You are signed in, so your account is not restricted. To appeal something else, such as a chat mute, "}
                        <a href="/support/new?kind=appeal">{"open an appeal under Support"}</a>
                        {"."}
                    </p>
                }
                <div class="sp-choice" role="group" aria-label="What do you want to do?">
                    <button type="button" id="appeal-mode-new" class={classes!("hh-filter", (!*existing).then_some("active"))}
                        aria-pressed={if *existing { "false" } else { "true" }} onclick={choose(false)}>{"Send a new appeal"}</button>
                    <button type="button" id="appeal-mode-existing" class={classes!("hh-filter", existing.then_some("active"))}
                        aria-pressed={if *existing { "true" } else { "false" }} onclick={choose(true)}>{"Read an appeal I sent"}</button>
                </div>
                <form class="sp-form" onsubmit={on_submit} novalidate=true>
                    <FormField
                        id="appeal-username"
                        label="Username"
                        autocomplete="username"
                        hint={"Your username, not your email address.".to_string()}
                        value={(*username).clone()}
                        on_input={field(username.clone(), "appeal-username")}
                        error={errors.get("appeal-username").cloned()}
                        disabled={*busy}
                        required=true
                    />
                    <FormField
                        id="appeal-password"
                        label="Password"
                        input_type="password"
                        autocomplete="current-password"
                        value={(*password).clone()}
                        on_input={field(password.clone(), "appeal-password")}
                        error={errors.get("appeal-password").cloned()}
                        disabled={*busy}
                        required=true
                    />
                    if *existing {
                        <FormField
                            id="appeal-id"
                            label="Appeal reference"
                            autocomplete="off"
                            hint={"Shown when you sent the appeal.".to_string()}
                            value={(*appeal_id).clone()}
                            on_input={field(appeal_id.clone(), "appeal-id")}
                            error={errors.get("appeal-id").cloned()}
                            disabled={*busy}
                            required=true
                        />
                    } else {
                        <FormField
                            id="appeal-subject"
                            label="Subject"
                            autocomplete="off"
                            hint={format!("{} to {} characters.", validation::CASE_SUBJECT_MIN, validation::CASE_SUBJECT_MAX)}
                            maxlength={validation::CASE_SUBJECT_MAX}
                            value={(*subject).clone()}
                            on_input={field(subject.clone(), "appeal-subject")}
                            error={errors.get("appeal-subject").cloned()}
                            disabled={*busy}
                            required=true
                        />
                        <TextArea
                            id="appeal-message"
                            label="Why should the decision be changed?"
                            value={(*message).clone()}
                            on_input={field(message.clone(), "appeal-message")}
                            max={validation::CASE_MESSAGE_MAX}
                            rows={7}
                            error={errors.get("appeal-message").cloned()}
                            disabled={*busy}
                        />
                    }
                    if let Some(failure) = &*failure {
                        <p class="error-banner" id="appeal-failure" role="alert">{failure}</p>
                    }
                    <div class="sp-actions">
                        <button type="submit" class="btn btn-primary" id="appeal-submit" disabled={*busy}>
                            { match (*busy, *existing) {
                                (true, _) => "Working…",
                                (false, true) => "Open my appeal",
                                (false, false) => "Send appeal",
                            } }
                        </button>
                        <Link<AppRoute> to={AppRoute::Login} classes="btn btn-secondary">{"Back to sign in"}</Link<AppRoute>>
                    </div>
                </form>
            </>
        },
    };

    html! { <div class="sp-page sp-appeal">{body}</div> }
}
