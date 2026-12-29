// `/forgot-password` and `/reset-password`.
//
// A reset needs a code: either the one mailed to a verified address, or the
// offline recovery key issued on the profile. Both are 48 characters.
use yew::prelude::*;
use yew_router::prelude::*;

use super::describe;
use crate::components::auth::{use_focus_request, FormField};
use crate::services::{api, support_service};
use crate::types::AppRoute;
use crate::utils::validation;

/// Shown after every accepted request, whatever the address, so the page
/// does not reveal which addresses have accounts.
pub(crate) const FORGOT_CONFIRMATION: &str =
    "If that address belongs to an account and has been verified, a reset code is on its way to it. The code works for 15 minutes.";

pub(crate) const RESET_NOTICE: &str =
    "Your password has been changed and every device has been signed out. Sign in with the new password, then issue a new recovery key on your profile: the old key no longer works.";

#[function_component(ForgotPasswordPage)]
pub fn forgot_password_page() -> Html {
    let email = use_state(String::new);
    let error = use_state(|| None::<String>);
    let failure = use_state(|| None::<String>);
    let unavailable = use_state(|| false);
    let sent = use_state(|| false);
    let busy = use_state(|| false);

    let on_email = {
        let (email, error, sent) = (email.clone(), error.clone(), sent.clone());
        Callback::from(move |text: String| {
            email.set(text);
            error.set(None);
            sent.set(false);
        })
    };
    let on_submit = {
        let (email, error, failure, unavailable, sent, busy) =
            (email.clone(), error.clone(), failure.clone(), unavailable.clone(), sent.clone(), busy.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *busy {
                return;
            }
            if let Err(text) = validation::validate_email(&email) {
                error.set(Some(text));
                return;
            }
            busy.set(true);
            failure.set(None);
            sent.set(false);
            let address = (*email).clone();
            let (failure, unavailable, sent, busy) = (failure.clone(), unavailable.clone(), sent.clone(), busy.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::forgot_password(&address).await {
                    Ok(()) => sent.set(true),
                    Err(error) if support_service::is_email_unavailable(&error) => unavailable.set(true),
                    Err(error) => failure.set(Some(describe(&error))),
                }
                busy.set(false);
            });
        })
    };

    html! {
        <div class="auth-page">
            <div class="auth-container">
                <div class="auth-header">
                    <h1 class="auth-title">{"Forgot your password?"}</h1>
                    <p class="auth-subtitle">{"Get a reset code by email"}</p>
                </div>
                if *sent {
                    <p class="notice-banner" role="status" id="forgot-confirmation">{FORGOT_CONFIRMATION}</p>
                }
                if *unavailable {
                    <p class="error-banner" role="alert" id="forgot-unavailable">
                        {"This server cannot send email at the moment. If you saved a recovery key, use it on the reset page instead."}
                    </p>
                }
                if let Some(failure) = &*failure {
                    <p class="error-banner" role="alert" id="forgot-failure">{failure}</p>
                }
                <form class="auth-form" onsubmit={on_submit} novalidate=true>
                    <FormField
                        id="forgot-email"
                        label="Email address of your account"
                        input_type="email"
                        autocomplete="email"
                        hint={"Codes are only sent to an address that was verified on the profile page. Wait a minute before asking again.".to_string()}
                        value={(*email).clone()}
                        on_input={on_email}
                        error={(*error).clone()}
                        disabled={*busy}
                        required=true
                        autofocus=true
                    />
                    <button type="submit" class="auth-button" id="forgot-submit" disabled={*busy}>
                        { if *busy { "Sending…" } else { "Send reset code" } }
                    </button>
                </form>
                <p class="auth-footer-text">
                    <Link<AppRoute> to={AppRoute::ResetPassword} classes="auth-link">{"I have a code or a recovery key"}</Link<AppRoute>>
                </p>
                <p class="auth-footer-text">
                    <Link<AppRoute> to={AppRoute::Login} classes="auth-link">{"Back to sign in"}</Link<AppRoute>>
                </p>
            </div>
        </div>
    }
}

#[function_component(ResetPasswordPage)]
pub fn reset_password_page() -> Html {
    let navigator = use_navigator();
    let code = use_state(String::new);
    let password = use_state(String::new);
    let again = use_state(String::new);
    let errors = use_state(std::collections::HashMap::<&'static str, String>::new);
    let failure = use_state(|| None::<String>);
    let busy = use_state(|| false);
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
    let on_submit = {
        let (code, password, again) = (code.clone(), password.clone(), again.clone());
        let (errors, failure, busy, focus) = (errors.clone(), failure.clone(), busy.clone(), focus.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *busy {
                return;
            }
            let mut found = std::collections::HashMap::new();
            let parsed = validation::parse_security_code(&code);
            if let Err(text) = &parsed {
                found.insert("reset-code", text.clone());
            }
            if let Err(text) = validation::validate_strong_password(&password) {
                found.insert("reset-password", text);
            }
            if *again != *password {
                found.insert("reset-again", "The two passwords do not match".to_string());
            }
            let Ok(parsed) = parsed.and_then(|code| if found.is_empty() { Ok(code) } else { Err(String::new()) }) else {
                let first = ["reset-code", "reset-password", "reset-again"].into_iter().find(|id| found.contains_key(id));
                errors.set(found);
                focus.set((focus.0.wrapping_add(1), first));
                return;
            };
            busy.set(true);
            failure.set(None);
            let secret = (*password).clone();
            let (failure, busy, navigator) = (failure.clone(), busy.clone(), navigator.clone());
            let (errors, focus) = (errors.clone(), focus.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::reset_password(&parsed, &secret).await {
                    Ok(()) => {
                        // Every session of the account is gone, this one included.
                        api::sign_out();
                        api::leave_notice(RESET_NOTICE);
                        if let Some(navigator) = navigator {
                            navigator.push(&AppRoute::Login);
                        }
                    }
                    Err(error) if support_service::is_invalid_code(&error) => failure.set(Some(
                        "The code or key was not accepted. It may be wrong, already used or more than 15 minutes old. Nothing was changed.".to_string(),
                    )),
                    // The server names the part of its rule the password broke.
                    Err(error) if support_service::is_password_policy(&error) => {
                        errors.set(std::collections::HashMap::from([("reset-password", describe(&error))]));
                        focus.set((focus.0.wrapping_add(1), Some("reset-password")));
                    }
                    Err(error) => failure.set(Some(describe(&error))),
                }
                busy.set(false);
            });
        })
    };

    html! {
        <div class="auth-page">
            <div class="auth-container">
                <div class="auth-header">
                    <h1 class="auth-title">{"Set a new password"}</h1>
                    <p class="auth-subtitle">{"With an emailed code or your recovery key"}</p>
                </div>
                if let Some(failure) = &*failure {
                    <p class="error-banner" role="alert" id="reset-failure" tabindex="-1">{failure}</p>
                }
                <form class="auth-form" onsubmit={on_submit} novalidate=true>
                    <FormField
                        id="reset-code"
                        label="Reset code or recovery key"
                        autocomplete="off"
                        hint={"48 characters (0-9 and a-f). An emailed code works for 15 minutes; a recovery key until it is used or replaced.".to_string()}
                        value={(*code).clone()}
                        on_input={field(code.clone(), "reset-code")}
                        error={errors.get("reset-code").cloned()}
                        disabled={*busy}
                        required=true
                        autofocus=true
                    />
                    <FormField
                        id="reset-password"
                        label="New password"
                        input_type="password"
                        autocomplete="new-password"
                        hint={validation::STRONG_PASSWORD_HINT.to_string()}
                        maxlength={validation::STRONG_PASSWORD_MAX}
                        value={(*password).clone()}
                        on_input={field(password.clone(), "reset-password")}
                        error={errors.get("reset-password").cloned()}
                        disabled={*busy}
                        required=true
                    />
                    <FormField
                        id="reset-again"
                        label="New password again"
                        input_type="password"
                        autocomplete="new-password"
                        value={(*again).clone()}
                        on_input={field(again.clone(), "reset-again")}
                        error={errors.get("reset-again").cloned()}
                        disabled={*busy}
                        required=true
                    />
                    <button type="submit" class="auth-button" id="reset-submit" disabled={*busy}>
                        { if *busy { "Changing…" } else { "Change password" } }
                    </button>
                </form>
                <p class="auth-footer-text">
                    {"Changing the password signs out every device and cancels the recovery key."}
                </p>
                <p class="auth-footer-text">
                    <Link<AppRoute> to={AppRoute::ForgotPassword} classes="auth-link">{"Email me a code"}</Link<AppRoute>>
                    {" · "}
                    <Link<AppRoute> to={AppRoute::Login} classes="auth-link">{"Back to sign in"}</Link<AppRoute>>
                </p>
            </div>
        </div>
    }
}
