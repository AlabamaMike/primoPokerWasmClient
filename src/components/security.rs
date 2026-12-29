// Account security and email preferences, shown on the profile page:
// sessions, the offline recovery key, email verification, optional email.
use gloo_timers::callback::Interval;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::auth::{focus_by_id, FormField, NETWORK_DOWN_MESSAGE};
use crate::services::support_service::{self, AccountSecurity, EmailPreferences, Revoke};
use crate::services::api;
use crate::types::{AppRoute, PokerError};
use crate::utils::{format, validation};

/// Seconds to wait before another verification code may be requested.
const RESEND_SECONDS: u32 = 60;

fn describe(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::AuthenticationError(_) => "Your session has ended. Please sign in again.".to_string(),
        PokerError::GameError(message) if support_service::is_wrong_password(error) => {
            let _ = message;
            "That is not your current password.".to_string()
        }
        PokerError::GameError(message) => message.clone(),
        _ => "The server sent a reply this page did not understand.".to_string(),
    }
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Failed(String),
    Ready(AccountSecurity),
}

#[derive(Clone, PartialEq)]
enum Note {
    None,
    Good(String),
    Bad(String),
}

fn note_line(note: &Note, id: &'static str) -> Html {
    match note {
        Note::Good(text) => html! { <p class="form-status success" role="status" {id}>{text}</p> },
        Note::Bad(text) => html! { <p class="form-status failure" role="alert" {id}>{text}</p> },
        Note::None => html! {},
    }
}

/// Copy text with the browser's clipboard, when it offers one.
fn copy_text(text: &str) -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return false };
    let get = |target: &JsValue, key: &str| js_sys::Reflect::get(target, &JsValue::from_str(key)).ok();
    let Some(clipboard) = get(&window, "navigator").and_then(|navigator| get(&navigator, "clipboard")) else {
        return false;
    };
    let Some(write) = get(&clipboard, "writeText").and_then(|write| write.dyn_into::<js_sys::Function>().ok()) else {
        return false;
    };
    write.call1(&clipboard, &JsValue::from_str(text)).is_ok()
}

#[derive(Properties, PartialEq)]
pub struct SecurityProps {
    /// The account's address. Verification belongs to an address, so the
    /// card reads its state again when this changes.
    pub email: String,
    /// Bumped by the page's Refresh button.
    #[prop_or_default]
    pub reload: u32,
}

/// Sessions, recovery key and email verification (`id="account-security"`).
#[function_component(SecurityCard)]
pub fn security_card(props: &SecurityProps) -> Html {
    let navigator = use_navigator();
    let loaded = use_state(|| Loaded::Loading);
    let attempt = use_state(|| 0u32);
    let session_note = use_state(|| Note::None);
    let working = use_state(|| false);
    // Asked before every session is ended, this one included.
    let confirm_all = use_state(|| false);

    // Recovery key: shown once, held in this component's memory only.
    let key_password = use_state(String::new);
    let key = use_state(|| None::<String>);
    let key_note = use_state(|| Note::None);
    let copied = use_state(|| false);

    // Email verification.
    let verify_password = use_state(String::new);
    let code = use_state(String::new);
    let verify_note = use_state(|| Note::None);
    let code_error = use_state(|| None::<String>);
    let cooldown = use_state(|| 0u32);
    let requested = use_state(|| false);

    {
        let loaded = loaded.clone();
        use_effect_with((props.email.clone(), props.reload, *attempt), move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                loaded.set(match support_service::account_security().await {
                    Ok(security) => Loaded::Ready(security),
                    Err(error) => Loaded::Failed(describe(&error)),
                });
            });
        });
    }
    // A link such as /profile#account-security or #email-verification lands
    // here once the card has its content.
    {
        let ready = matches!(&*loaded, Loaded::Ready(_));
        use_effect_with(ready, move |ready| {
            if *ready {
                let target = web_sys::window()
                    .and_then(|window| window.location().hash().ok())
                    .map(|hash| hash.trim_start_matches('#').to_string())
                    .filter(|id| ["account-security", "email-verification", "email-preferences"].contains(&id.as_str()))
                    .and_then(|id| web_sys::window()?.document()?.get_element_by_id(&id));
                if let Some(target) = target {
                    target.scroll_into_view();
                }
            }
        });
    }
    // Count the resend cooldown down, one second at a time.
    {
        let cooldown = cooldown.clone();
        use_effect_with(*cooldown > 0, move |running| {
            let timer = running.then(|| {
                let left = std::rc::Rc::new(std::cell::Cell::new(*cooldown));
                Interval::new(1_000, move || {
                    left.set(left.get().saturating_sub(1));
                    cooldown.set(left.get());
                })
            });
            move || drop(timer)
        });
    }

    let refresh = {
        let attempt = attempt.clone();
        move || attempt.set(*attempt + 1)
    };
    let on_retry = {
        let refresh = refresh.clone();
        Callback::from(move |_: MouseEvent| refresh())
    };

    // End sessions. Ending this browser's own session signs it out here too.
    let revoke = {
        let (session_note, working, confirm_all, refresh) =
            (session_note.clone(), working.clone(), confirm_all.clone(), refresh.clone());
        move |which: Revoke, includes_this: bool| {
            let (session_note, working, confirm_all, refresh, navigator) =
                (session_note.clone(), working.clone(), confirm_all.clone(), refresh.clone(), navigator.clone());
            Callback::from(move |_: MouseEvent| {
                if *working {
                    return;
                }
                if which == Revoke::All && !*confirm_all {
                    confirm_all.set(true);
                    return;
                }
                confirm_all.set(false);
                working.set(true);
                session_note.set(Note::None);
                let which = which.clone();
                let (session_note, working, refresh, navigator) =
                    (session_note.clone(), working.clone(), refresh.clone(), navigator.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    match support_service::revoke(&which).await {
                        Ok(_) if includes_this => {
                            // The server has already ended this session: drop
                            // it here without calling the server again.
                            api::sign_out();
                            api::leave_notice("You have been signed out on every device. Sign in again to continue.");
                            if let Some(navigator) = navigator {
                                navigator.push(&AppRoute::Login);
                            }
                            return;
                        }
                        Ok(count) => {
                            session_note.set(Note::Good(match count {
                                0 => "That session had already ended.".to_string(),
                                1 => "1 session signed out.".to_string(),
                                many => format!("{} sessions signed out.", many),
                            }));
                            refresh();
                        }
                        Err(error) => session_note.set(Note::Bad(describe(&error))),
                    }
                    working.set(false);
                });
            })
        }
    };
    let on_keep = {
        let confirm_all = confirm_all.clone();
        Callback::from(move |_: MouseEvent| confirm_all.set(false))
    };

    let on_key_password = {
        let (key_password, key_note) = (key_password.clone(), key_note.clone());
        Callback::from(move |text: String| {
            key_password.set(text);
            key_note.set(Note::None);
        })
    };
    // True once a key was issued on this page, so the status does not wait
    // for the reload of the security summary.
    let key_issued = use_state(|| false);
    let on_issue = {
        let key_issued = key_issued.clone();
        let (key_password, key, key_note, working, copied, refresh) =
            (key_password.clone(), key.clone(), key_note.clone(), working.clone(), copied.clone(), refresh.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *working {
                return;
            }
            if key_password.is_empty() {
                key_note.set(Note::Bad("Enter your current password to issue a key.".to_string()));
                focus_by_id("recovery-password");
                return;
            }
            working.set(true);
            key_note.set(Note::None);
            copied.set(false);
            let secret = (*key_password).clone();
            let (key_password, key, key_note, working, refresh) =
                (key_password.clone(), key.clone(), key_note.clone(), working.clone(), refresh.clone());
            let key_issued = key_issued.clone();
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::issue_recovery_key(&secret).await {
                    Ok(issued) => {
                        key_password.set(String::new());
                        key.set(Some(issued));
                        key_issued.set(true);
                        refresh();
                    }
                    Err(error) => key_note.set(Note::Bad(describe(&error))),
                }
                working.set(false);
            });
        })
    };
    let on_copy = {
        let (key, copied) = (key.clone(), copied.clone());
        Callback::from(move |_: MouseEvent| {
            if let Some(key) = &*key {
                copied.set(copy_text(key));
            }
        })
    };
    let on_stored = {
        let (key, key_note, copied) = (key.clone(), key_note.clone(), copied.clone());
        Callback::from(move |_: MouseEvent| {
            // Forget the key: it cannot be shown again.
            key.set(None);
            copied.set(false);
            key_note.set(Note::Good("Recovery key set. Any earlier key no longer works.".to_string()));
        })
    };

    let on_verify_password = {
        let (verify_password, verify_note) = (verify_password.clone(), verify_note.clone());
        Callback::from(move |text: String| {
            verify_password.set(text);
            verify_note.set(Note::None);
        })
    };
    let on_request = {
        let (verify_password, verify_note, working, cooldown, requested) =
            (verify_password.clone(), verify_note.clone(), working.clone(), cooldown.clone(), requested.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *working || *cooldown > 0 {
                return;
            }
            if verify_password.is_empty() {
                verify_note.set(Note::Bad("Enter your current password to get a code.".to_string()));
                focus_by_id("verify-password");
                return;
            }
            working.set(true);
            verify_note.set(Note::None);
            let secret = (*verify_password).clone();
            let (verify_password, verify_note, working, cooldown, requested) =
                (verify_password.clone(), verify_note.clone(), working.clone(), cooldown.clone(), requested.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::request_verification(&secret).await {
                    Ok(()) => {
                        verify_password.set(String::new());
                        requested.set(true);
                        cooldown.set(RESEND_SECONDS);
                        verify_note.set(Note::Good(
                            "A code is on its way to your address. It works for 15 minutes. Enter it below.".to_string(),
                        ));
                    }
                    Err(error) if support_service::is_email_unavailable(&error) => verify_note.set(Note::Bad(
                        "The server could not send the email. Try again in a minute.".to_string(),
                    )),
                    Err(error) => verify_note.set(Note::Bad(describe(&error))),
                }
                working.set(false);
            });
        })
    };
    let on_code = {
        let (code, code_error) = (code.clone(), code_error.clone());
        Callback::from(move |text: String| {
            code.set(text);
            code_error.set(None);
        })
    };
    let on_confirm = {
        let (code, code_error, verify_note, working, requested, refresh) =
            (code.clone(), code_error.clone(), verify_note.clone(), working.clone(), requested.clone(), refresh.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *working {
                return;
            }
            let parsed = match validation::parse_security_code(&code) {
                Ok(parsed) => parsed,
                Err(text) => {
                    code_error.set(Some(text));
                    focus_by_id("verify-code");
                    return;
                }
            };
            working.set(true);
            let (code, code_error, verify_note, working, requested, refresh) =
                (code.clone(), code_error.clone(), verify_note.clone(), working.clone(), requested.clone(), refresh.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::confirm_email(&parsed).await {
                    Ok(()) => {
                        code.set(String::new());
                        requested.set(false);
                        verify_note.set(Note::Good("Email address verified.".to_string()));
                        refresh();
                    }
                    Err(error) if support_service::is_invalid_code(&error) => code_error.set(Some(
                        "That code was not accepted. It may be mistyped, already used or more than 15 minutes old.".to_string(),
                    )),
                    Err(error) => code_error.set(Some(describe(&error))),
                }
                working.set(false);
            });
        })
    };

    let body = match &*loaded {
        Loaded::Loading => html! { <p class="profile-muted" role="status">{"Loading security settings…"}</p> },
        Loaded::Failed(error) => html! {
            <div class="profile-state" role="alert">
                <p>{format!("Could not load your security settings: {}", error)}</p>
                <button type="button" class="btn btn-secondary" onclick={on_retry}>{"Try again"}</button>
            </div>
        },
        Loaded::Ready(security) => {
            let others = security.sessions.iter().filter(|session| !session.current).count();
            let time = |text: &str| format::timestamp(&support_service::sql_time_text(text));
            html! {
                <div class="sec-grid">
                    <section class="sec-block" aria-labelledby="sec-sessions-title">
                        <h3 id="sec-sessions-title">{"Where you are signed in"}</h3>
                        <ul class="sec-sessions">
                            { for security.sessions.iter().map(|session| html! {
                                <li key={session.id.clone()} class={classes!(session.current.then_some("current"))} data-testid="session-row">
                                    <span class="sec-session-text">
                                        <span class="sec-session-when">{format!("Signed in {}", time(&session.created_at))}</span>
                                        if session.current {
                                            <span class="hh-tag" data-testid="session-current">{"This browser"}</span>
                                        }
                                        <span class="profile-muted" data-testid="session-client">
                                            { match session.client_hint() {
                                                Some(hint) => format!("Reported as {}", hint),
                                                None => "Browser and device not reported".to_string(),
                                            } }
                                        </span>
                                        <span class="profile-muted">{format!("Ends {} unless renewed", time(&session.expires_at))}</span>
                                    </span>
                                    if !session.current {
                                        <button type="button" class="btn btn-secondary sec-small" disabled={*working}
                                            onclick={revoke(Revoke::One(session.id.clone()), false)}>
                                            {"Sign out"}<span class="sr-only">{format!(" the session from {}", time(&session.created_at))}</span>
                                        </button>
                                    }
                                </li>
                            }) }
                        </ul>
                        <p class="profile-muted" data-testid="session-hint-note">{"The browser and device are what each browser said about itself when it signed in. Treat them as a hint: they are easy to fake, and older sessions have none. The sign-in time is the server's own."}</p>
                        <div class="chips-actions">
                            if others > 0 {
                                <button type="button" class="btn btn-secondary" id="sessions-revoke-others" disabled={*working}
                                    onclick={revoke(Revoke::Others, false)}>
                                    { if others == 1 { "Sign out the other session".to_string() } else { format!("Sign out the {} other sessions", others) } }
                                </button>
                            }
                            if *confirm_all {
                                <button type="button" class="btn btn-danger" id="sessions-revoke-all-confirm" disabled={*working}
                                    onclick={revoke(Revoke::All, true)}>{"Yes, sign out everywhere"}</button>
                                <button type="button" class="btn btn-secondary" onclick={on_keep} disabled={*working}>{"Cancel"}</button>
                            } else {
                                <button type="button" class="btn btn-secondary" id="sessions-revoke-all" disabled={*working}
                                    onclick={revoke(Revoke::All, true)}>{"Sign out everywhere"}</button>
                            }
                        </div>
                        if *confirm_all {
                            <p class="profile-muted" role="alert">{"This ends every session, including this one. You will need to sign in again here."}</p>
                        }
                        { note_line(&session_note, "sessions-note") }
                    </section>

                    <section class="sec-block" aria-labelledby="sec-key-title">
                        <h3 id="sec-key-title">{"Recovery key"}</h3>
                        <p class="sec-status" data-testid="recovery-status">
                            { if security.recovery_key_set || *key_issued { "A recovery key is set." } else { "No recovery key is set." } }
                        </p>
                        <p class="profile-muted">{"A recovery key lets you set a new password without email. It is shown once."}</p>
                        { match &*key {
                            Some(issued) => html! {
                                <div class="sec-key" role="group" aria-label="Your new recovery key">
                                    <code class="sec-key-value" id="recovery-key" tabindex="0">{issued}</code>
                                    <p class="sec-warning" role="alert">
                                        {"Store this key offline now: write it down or print it. It will not be shown again, and it replaces any previous key. Anyone who has it can change your password."}
                                    </p>
                                    <div class="chips-actions">
                                        <button type="button" class="btn btn-secondary" id="recovery-copy" onclick={on_copy}>
                                            { if *copied { "Copied" } else { "Copy" } }
                                        </button>
                                        <button type="button" class="btn btn-primary" id="recovery-stored" onclick={on_stored}>{"I have stored it"}</button>
                                    </div>
                                </div>
                            },
                            None => html! {
                                <form class="profile-form" onsubmit={on_issue} novalidate=true>
                                    <FormField
                                        id="recovery-password"
                                        label="Current password"
                                        input_type="password"
                                        autocomplete="current-password"
                                        value={(*key_password).clone()}
                                        on_input={on_key_password}
                                        disabled={*working}
                                    />
                                    <button type="submit" class="btn btn-secondary" id="recovery-issue" disabled={*working}>
                                        { if security.recovery_key_set || *key_issued { "Replace the recovery key" } else { "Issue a recovery key" } }
                                    </button>
                                </form>
                            },
                        } }
                        { note_line(&key_note, "recovery-note") }
                    </section>

                    <section class="sec-block" aria-labelledby="sec-email-title" id="email-verification">
                        <h3 id="sec-email-title">{"Email verification"}</h3>
                        <p class="sec-status" data-testid="email-status">
                            { if security.email_verified {
                                format!("{} is verified.", props.email)
                            } else {
                                format!("{} is not verified.", props.email)
                            } }
                        </p>
                        if !security.email_available {
                            <p class="profile-muted" data-testid="email-unavailable">
                                {"This server cannot send email, so addresses cannot be verified and reset codes cannot be mailed. A recovery key still works."}
                            </p>
                        }
                        if security.email_available && security.email_restricted {
                            <p class="profile-muted" data-testid="email-restricted">
                                {"This is a test server: it sends email only to approved test mailboxes. A code requested for any other address will not arrive. A recovery key still works."}
                            </p>
                        }
                        if !security.email_verified {
                            <p class="profile-muted">{"A verified address can receive password reset codes and the optional emails below."}</p>
                            <form class="profile-form" onsubmit={on_request} novalidate=true>
                                <FormField
                                    id="verify-password"
                                    label="Current password"
                                    input_type="password"
                                    autocomplete="current-password"
                                    value={(*verify_password).clone()}
                                    on_input={on_verify_password}
                                    disabled={*working || !security.email_available}
                                />
                                <button type="submit" class="btn btn-secondary" id="verify-request"
                                    disabled={*working || *cooldown > 0 || !security.email_available}>
                                    { match (*cooldown, *requested) {
                                        (0, false) => "Email me a code".to_string(),
                                        (0, true) => "Email me another code".to_string(),
                                        (seconds, _) => format!("Another code in {} s", seconds),
                                    } }
                                </button>
                            </form>
                            <form class="profile-form" onsubmit={on_confirm} novalidate=true>
                                <FormField
                                    id="verify-code"
                                    label="Code from the email"
                                    autocomplete="one-time-code"
                                    hint={"48 characters. Codes work for 15 minutes.".to_string()}
                                    value={(*code).clone()}
                                    on_input={on_code}
                                    error={(*code_error).clone()}
                                    disabled={*working || !security.email_available}
                                />
                                <button type="submit" class="btn btn-secondary" id="verify-confirm"
                                    disabled={*working || !security.email_available}>{"Verify address"}</button>
                            </form>
                        }
                        { note_line(&verify_note, "verify-note") }
                    </section>
                </div>
            }
        }
    };

    html! {
        <section class="profile-card profile-card-wide" aria-labelledby="security-title" id="account-security">
            <h2 id="security-title">{"Account security"}</h2>
            {body}
            <EmailPreferencesForm
                email={props.email.clone()}
                reload={props.reload + *attempt}
                email_available={!matches!(&*loaded, Loaded::Ready(security) if !security.email_available)}
            />
            <crate::components::notifications::NotificationPreferencesForm />
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct PreferencesProps {
    email: String,
    reload: u32,
    email_available: bool,
}

/// Optional email: staff updates to cases and tournament reminders. Both
/// start unchecked and are only saved for a verified address.
#[function_component(EmailPreferencesForm)]
fn email_preferences_form(props: &PreferencesProps) -> Html {
    let stored = use_state(|| None::<EmailPreferences>);
    let chosen = use_state(EmailPreferences::default);
    let load_error = use_state(|| None::<String>);
    let note = use_state(|| Note::None);
    let unverified = use_state(|| false);
    let saving = use_state(|| false);

    // Read again whenever the address changes: preferences belong to it.
    {
        let (stored, chosen, load_error) = (stored.clone(), chosen.clone(), load_error.clone());
        use_effect_with((props.email.clone(), props.reload), move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::email_preferences().await {
                    Ok(preferences) => {
                        chosen.set(preferences);
                        stored.set(Some(preferences));
                        load_error.set(None);
                    }
                    Err(error) => load_error.set(Some(describe(&error))),
                }
            });
        });
    }

    let toggle = |tournaments: bool| {
        let (chosen, note, unverified) = (chosen.clone(), note.clone(), unverified.clone());
        Callback::from(move |event: Event| {
            let input: web_sys::HtmlInputElement = event.target_unchecked_into();
            let mut next = *chosen;
            if tournaments {
                next.tournaments = input.checked();
            } else {
                next.support = input.checked();
            }
            chosen.set(next);
            note.set(Note::None);
            unverified.set(false);
        })
    };
    let on_submit = {
        let (stored, chosen, note, unverified, saving) =
            (stored.clone(), chosen.clone(), note.clone(), unverified.clone(), saving.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *saving {
                return;
            }
            saving.set(true);
            note.set(Note::None);
            unverified.set(false);
            let wanted = *chosen;
            let (stored, chosen, note, unverified, saving) =
                (stored.clone(), chosen.clone(), note.clone(), unverified.clone(), saving.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::save_email_preferences(wanted).await {
                    Ok(saved) => {
                        chosen.set(saved);
                        stored.set(Some(saved));
                        note.set(Note::Good("Email preferences saved.".to_string()));
                    }
                    Err(error) if support_service::needs_verified_email(&error) => unverified.set(true),
                    Err(error) => note.set(Note::Bad(describe(&error))),
                }
                saving.set(false);
            });
        })
    };
    let on_go_verify = Callback::from(|event: MouseEvent| {
        event.prevent_default();
        focus_by_id("verify-password");
    });

    let changed = stored.is_some_and(|stored| stored != *chosen);
    let disabled = *saving || stored.is_none() || !props.email_available;
    html! {
        <section class="sec-block sec-preferences" aria-labelledby="sec-mail-title" id="email-preferences">
            <h3 id="sec-mail-title">{"Optional email"}</h3>
            <p class="profile-muted">
                {"Both are off unless you turn them on, and need a verified address. Security and verification emails are sent regardless. The emails contain no case text or event details: you read those here."}
            </p>
            if let Some(error) = &*load_error {
                <p class="form-status failure" role="alert">{format!("Could not load your email preferences: {}", error)}</p>
            }
            <form class="profile-form" onsubmit={on_submit} novalidate=true>
                <label class="checkbox-label" for="mail-support">
                    <input type="checkbox" id="mail-support" checked={chosen.support} onchange={toggle(false)} {disabled} />
                    <span class="checkbox-text">{"Email me when support staff reply to one of my cases"}</span>
                </label>
                <label class="checkbox-label" for="mail-tournaments">
                    <input type="checkbox" id="mail-tournaments" checked={chosen.tournaments} onchange={toggle(true)} {disabled} />
                    <span class="checkbox-text">{"Email me shortly before a scheduled tournament I entered starts"}</span>
                </label>
                <button type="submit" class="btn btn-secondary" id="mail-save" disabled={disabled || !changed}>
                    { if *saving { "Saving…" } else { "Save email preferences" } }
                </button>
                if *unverified {
                    <p class="form-status failure" role="alert" id="mail-unverified">
                        {"Verify your email address first: these emails are only sent to a verified address. "}
                        <a href="#email-verification" onclick={on_go_verify}>{"Go to email verification"}</a>
                    </p>
                }
                { note_line(&note, "mail-note") }
            </form>
        </section>
    }
}
