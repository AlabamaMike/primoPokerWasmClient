// Sign-in and registration pages.
//
// Navigation after a successful sign-in is done by the app shell: storing the
// session re-renders the route guards, which send a signed-in visitor on to
// the lobby (or back to the page they originally asked for).
use std::collections::HashMap;

use gloo_storage::{LocalStorage, Storage};
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlInputElement};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::services::{api, auth_service};
use crate::types::{AppRoute, PokerError};
use crate::utils::validation;

const REMEMBER_KEY: &str = "primo_poker_remember";
const REMEMBERED_USERNAME_KEY: &str = "primo_poker_username";

pub const NETWORK_DOWN_MESSAGE: &str =
    "Can't reach the poker server. Check your connection and try again.";

/// Move keyboard focus to the element with this id (after the next render).
pub fn focus_by_id(id: &str) {
    let element = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
        .and_then(|element| element.dyn_into::<HtmlElement>().ok());
    if let Some(element) = element {
        let _ = element.focus();
    }
}

/// Focus a field once it has been rendered (and re-enabled). The counter
/// makes repeated requests for the same field distinct.
#[hook]
pub fn use_focus_request() -> UseStateHandle<(u32, Option<&'static str>)> {
    let request = use_state(|| (0u32, None::<&'static str>));
    {
        let request = request.clone();
        use_effect_with(*request, move |(_, id)| {
            if let Some(id) = id {
                focus_by_id(id);
            }
            let _ = request;
        });
    }
    request
}

fn request_focus(request: &UseStateHandle<(u32, Option<&'static str>)>, id: &'static str) {
    request.set((request.0.wrapping_add(1), Some(id)));
}

// One labelled input with its hint and error text wired up for assistive
// technology (`aria-describedby`, `aria-invalid`, error announced as an alert).
#[derive(Properties, PartialEq)]
pub struct FormFieldProps {
    pub id: &'static str,
    pub label: &'static str,
    pub value: String,
    pub on_input: Callback<String>,
    #[prop_or("text")]
    pub input_type: &'static str,
    #[prop_or_default]
    pub placeholder: &'static str,
    #[prop_or_default]
    pub autocomplete: &'static str,
    #[prop_or_default]
    pub hint: Option<String>,
    #[prop_or_default]
    pub error: Option<String>,
    #[prop_or_default]
    pub disabled: bool,
    #[prop_or_default]
    pub required: bool,
    #[prop_or_default]
    pub optional: bool,
    #[prop_or_default]
    pub autofocus: bool,
    #[prop_or_default]
    pub maxlength: Option<usize>,
    #[prop_or_default]
    pub inputmode: Option<&'static str>,
    #[prop_or_default]
    pub on_blur: Callback<()>,
}

#[function_component(FormField)]
pub fn form_field(props: &FormFieldProps) -> Html {
    let revealed = use_state(|| false);
    let is_password = props.input_type == "password";
    // The `autofocus` attribute is ignored for elements added after page
    // load, so focus the field when it is first rendered.
    {
        let (autofocus, id) = (props.autofocus, props.id);
        use_effect_with((), move |_| {
            if autofocus {
                focus_by_id(id);
            }
        });
    }
    let hint_id = format!("{}-hint", props.id);
    let error_id = format!("{}-error", props.id);

    let on_input = {
        let on_input = props.on_input.clone();
        Callback::from(move |event: InputEvent| {
            let input: HtmlInputElement = event.target_unchecked_into();
            on_input.emit(input.value());
        })
    };
    let on_blur = props.on_blur.reform(|_: FocusEvent| ());
    let on_toggle = {
        let revealed = revealed.clone();
        Callback::from(move |_| revealed.set(!*revealed))
    };

    let described_by = match (&props.error, &props.hint) {
        (Some(_), Some(_)) => Some(format!("{} {}", error_id, hint_id)),
        (Some(_), None) => Some(error_id.clone()),
        (None, Some(_)) => Some(hint_id.clone()),
        (None, None) => None,
    };
    let input_type = if is_password && *revealed { "text" } else { props.input_type };

    html! {
        <div class="form-group">
            <label for={props.id} class="form-label">
                {props.label}
                if props.optional {
                    <span class="form-optional">{" (optional)"}</span>
                }
            </label>
            <div class={classes!("input-wrapper", is_password.then_some("password-input-wrapper"))}>
                <input
                    type={input_type}
                    id={props.id}
                    name={props.id}
                    class={classes!("form-input", props.error.is_some().then_some("error"))}
                    placeholder={props.placeholder}
                    value={props.value.clone()}
                    oninput={on_input}
                    onblur={on_blur}
                    disabled={props.disabled}
                    required={props.required}
                    autocomplete={props.autocomplete}
                    autocapitalize="none"
                    spellcheck="false"
                    maxlength={props.maxlength.map(|max| max.to_string())}
                    inputmode={props.inputmode}
                    aria-invalid={props.error.is_some().then_some("true")}
                    aria-describedby={described_by}
                />
                if is_password {
                    <button
                        type="button"
                        class="password-toggle"
                        onclick={on_toggle}
                        disabled={props.disabled}
                        aria-pressed={if *revealed { "true" } else { "false" }}
                        aria-label={format!("Show {}", props.label.to_lowercase())}
                    >
                        { if *revealed { "Hide" } else { "Show" } }
                    </button>
                }
            </div>
            if let Some(error) = &props.error {
                <p class="field-error" id={error_id} role="alert">{error}</p>
            }
            if let Some(hint) = &props.hint {
                <p class="field-hint" id={hint_id}>{hint}</p>
            }
        </div>
    }
}

fn unexpected(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::AuthenticationError(message) | PokerError::GameError(message) => message.clone(),
        _ => "The server sent a reply this page did not understand. Please try again.".to_string(),
    }
}

const WRONG_CREDENTIALS: &str = "Incorrect username or password";

/// Where a failed sign-in should be reported: `(field id, message)`, with
/// `"form"` for problems that belong to no single field.
fn login_failure(error: &PokerError) -> (&'static str, String) {
    match error {
        PokerError::AuthenticationError(message) | PokerError::GameError(message)
            if message.contains("Invalid username or password") =>
        {
            ("form", WRONG_CREDENTIALS.to_string())
        }
        PokerError::AuthenticationError(message) if message.contains("User not found") => (
            "username",
            "No account matches that username or email".to_string(),
        ),
        PokerError::AuthenticationError(message) if message.contains("Invalid password") => {
            ("password", "Incorrect password".to_string())
        }
        other => ("form", unexpected(other)),
    }
}

/// A sign-in refused with `403 ACCOUNT_RESTRICTED`.
fn is_restricted(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("ACCOUNT_RESTRICTED")
        || matches!(error, PokerError::GameError(message) if message == "Account restricted")
}

/// What the login page says about a restriction: which one, and until when.
fn restriction_text(restriction: &api::Restriction) -> String {
    let (verb, noun) = match restriction.verb() {
        "banned" => ("banned", "ban"),
        "suspended" => ("suspended", "suspension"),
        _ => ("restricted", "restriction"),
    };
    let until = match restriction.expires_at {
        Some(millis) => format!(
            "The {} ends on {}.",
            noun,
            crate::utils::format::timestamp(&crate::services::support_service::millis_text(millis))
        ),
        None => format!("It stays {} until staff lift it.", verb),
    };
    format!("This account has been {} by staff, so you cannot sign in. {}", verb, until)
}

fn register_failure(error: &PokerError) -> (&'static str, String) {
    let message = match error {
        PokerError::GameError(message) | PokerError::AuthenticationError(message) => message.as_str(),
        _ => "",
    };
    // The launch controls: each code has one sentence, and the status is
    // read again because this page's idea of it was out of date.
    if let Some(code) = api::error_code(error) {
        // "This invitation cannot be used" stops a registration only in
        // invitation mode. In open mode the server ignores a code it cannot
        // use, so that refusal there means the mode has just changed (the
        // status is read again by `rejected`), not that the player must
        // find another code.
        let invite_mode = crate::services::status_service::registration() == Some(crate::services::status_service::Registration::Invite);
        if code == "INVITE_INVALID" && !invite_mode {
            crate::services::status_service::rejected(&code);
            return ("reg-invite", "The server did not accept this invitation code. The registration rules may have just changed: check the note above the form, or clear this field to register without a code.".to_string());
        }
        if let Some(text) = crate::services::status_service::rejected(&code) {
            let field = if matches!(code.as_str(), "INVITE_REQUIRED" | "INVITE_INVALID") { "reg-invite" } else { "form" };
            return (field, text.to_string());
        }
    }
    if message.contains("Username or email already exists") {
        ("form", "That username or email already belongs to an account".to_string())
    } else if message.contains("Username already exists") {
        ("reg-username", "That username is already taken".to_string())
    } else if message.contains("Email already exists") {
        ("reg-email", "An account with that email already exists".to_string())
    } else if message.contains("Invalid email") {
        ("reg-email", "Enter a valid email address, like name@example.com".to_string())
    } else if api::error_code(error).as_deref() == Some("PASSWORD_POLICY")
        || api::error_field(error).as_deref() == Some("password")
        || message.starts_with("Password must")
    {
        // The server names the part of the rule that failed.
        ("reg-password", message.to_string())
    } else {
        ("form", unexpected(error))
    }
}

#[function_component(LoginPage)]
pub fn login_page() -> Html {
    let remembered = LocalStorage::get::<bool>(REMEMBER_KEY).unwrap_or(false);
    let username = use_state(|| {
        if remembered {
            LocalStorage::get::<String>(REMEMBERED_USERNAME_KEY).unwrap_or_default()
        } else {
            String::new()
        }
    });
    let password = use_state(String::new);
    let remember = use_state(|| remembered);
    let loading = use_state(|| false);
    let errors = use_state(HashMap::<&'static str, String>::new);
    // One-shot note such as "Your session has expired".
    let notice = use_state(api::take_notice);
    // A restriction a table reported before signing the player out, or the
    // one a refused sign-in states.
    let restriction = use_state(api::take_restriction);
    let focus = use_focus_request();

    let on_username = {
        let (username, errors) = (username.clone(), errors.clone());
        Callback::from(move |value: String| {
            username.set(value);
            if !errors.is_empty() {
                errors.set(HashMap::new());
            }
        })
    };
    let on_password = {
        let (password, errors) = (password.clone(), errors.clone());
        Callback::from(move |value: String| {
            password.set(value);
            if !errors.is_empty() {
                errors.set(HashMap::new());
            }
        })
    };
    let on_remember = {
        let remember = remember.clone();
        Callback::from(move |event: Event| {
            let input: HtmlInputElement = event.target_unchecked_into();
            remember.set(input.checked());
        })
    };

    let on_submit = {
        let (username, password, remember) = (username.clone(), password.clone(), remember.clone());
        let (loading, errors, focus) = (loading.clone(), errors.clone(), focus.clone());
        let (restriction, notice) = (restriction.clone(), notice.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *loading {
                return;
            }
            let name = username.trim().to_string();
            let mut found = HashMap::new();
            if name.is_empty() {
                found.insert("username", "Enter your username or email".to_string());
            }
            if password.is_empty() {
                found.insert("password", "Enter your password".to_string());
            }
            if !found.is_empty() {
                let first = if found.contains_key("username") { "username" } else { "password" };
                errors.set(found);
                request_focus(&focus, first);
                return;
            }

            let keep = *remember;
            let _ = LocalStorage::set(REMEMBER_KEY, keep);
            if keep {
                let _ = LocalStorage::set(REMEMBERED_USERNAME_KEY, &name);
            } else {
                LocalStorage::delete(REMEMBERED_USERNAME_KEY);
            }

            loading.set(true);
            errors.set(HashMap::new());
            let secret = (*password).clone();
            restriction.set(None);
            let (loading, errors, focus) = (loading.clone(), errors.clone(), focus.clone());
            let (restriction, notice) = (restriction.clone(), notice.clone());
            wasm_bindgen_futures::spawn_local(async move {
                // On success the shell's route guard leaves this page.
                if let Err(error) = auth_service::login(&name, &secret, keep).await {
                    loading.set(false);
                    // The password was right, but staff have suspended or
                    // banned the account.
                    if is_restricted(&error) {
                        restriction.set(Some(api::error_restriction(&error).unwrap_or(api::Restriction {
                            kind: String::new(),
                            expires_at: None,
                        })));
                        notice.set(None);
                        request_focus(&focus, "login-restriction");
                        return;
                    }
                    let (field, message) = login_failure(&error);
                    errors.set(HashMap::from([(field, message)]));
                    request_focus(&focus, if field == "form" { "login-error" } else { field });
                }
            });
        })
    };

    html! {
        <div class="auth-page">
            <div class="auth-container">
                <div class="auth-header">
                    <h1 class="auth-title">{"Sign in"}</h1>
                    <p class="auth-subtitle">{"Welcome back to Primo Poker"}</p>
                </div>

                if let Some(restriction) = &*restriction {
                    <div class="error-banner restriction-banner" id="login-restriction" role="alert" tabindex="-1">
                        <p>{restriction_text(restriction)}</p>
                        <p>
                            <Link<AppRoute> to={AppRoute::Appeal} classes="auth-link">{"Send an appeal"}</Link<AppRoute>>
                            {" if you think this is a mistake."}
                        </p>
                    </div>
                } else if let Some(notice) = &*notice {
                    <p class="notice-banner" role="status">{notice}</p>
                }
                if let Some(error) = errors.get("form") {
                    <p class="error-banner" id="login-error" role="alert" tabindex="-1">{error}</p>
                }

                <form class="auth-form" onsubmit={on_submit} novalidate=true>
                    <FormField
                        id="username"
                        label="Username or email"
                        placeholder="Enter your username or email"
                        autocomplete="username"
                        value={(*username).clone()}
                        on_input={on_username}
                        error={errors.get("username").cloned()}
                        disabled={*loading}
                        required=true
                        autofocus=true
                    />
                    <FormField
                        id="password"
                        label="Password"
                        input_type="password"
                        placeholder="Enter your password"
                        autocomplete="current-password"
                        value={(*password).clone()}
                        on_input={on_password}
                        error={errors.get("password").cloned()}
                        disabled={*loading}
                        required=true
                    />

                    <label class="checkbox-label" for="remember">
                        <input
                            type="checkbox"
                            id="remember"
                            checked={*remember}
                            onchange={on_remember}
                            disabled={*loading}
                        />
                        <span class="checkbox-text">{"Remember me on this device"}</span>
                    </label>

                    <button type="submit" class="auth-button" disabled={*loading} aria-busy={if *loading { "true" } else { "false" }}>
                        if *loading {
                            <span class="button-spinner" aria-hidden="true"></span>
                            {"Signing in…"}
                        } else {
                            {"Sign in"}
                        }
                    </button>
                </form>

                <p class="auth-footer-text">
                    {"New to Primo Poker? "}
                    <Link<AppRoute> to={AppRoute::Register} classes="auth-link">{"Create an account"}</Link<AppRoute>>
                </p>
                <p class="auth-footer-text auth-help-links">
                    <Link<AppRoute> to={AppRoute::ForgotPassword} classes="auth-link">{"Forgot your password?"}</Link<AppRoute>>
                    {" · "}
                    <Link<AppRoute> to={AppRoute::Appeal} classes="auth-link">{"Suspended or banned? Send an appeal"}</Link<AppRoute>>
                </p>
            </div>
        </div>
    }
}

#[derive(Clone, Default, PartialEq)]
struct RegisterForm {
    username: String,
    email: String,
    display_name: String,
    password: String,
    confirm: String,
    /// The invitation code as typed. Kept in memory only.
    invite: String,
    /// True in invitation mode: the code is required.
    invite_required: bool,
}

const REGISTER_FIELDS: [&str; 6] = [
    "reg-invite",
    "reg-username",
    "reg-email",
    "reg-display-name",
    "reg-password",
    "reg-confirm-password",
];

impl RegisterForm {
    fn check(&self, field: &str) -> Result<(), String> {
        match field {
            "reg-username" => validation::validate_username(self.username.trim()),
            "reg-email" => validation::validate_email(self.email.trim()),
            "reg-display-name" if self.display_name.trim().is_empty() => Ok(()),
            "reg-display-name" => validation::validate_profile_display_name(&self.display_name),
            "reg-password" => validation::validate_password(&self.password),
            "reg-invite" => match auth_service::invite_code(&self.invite) {
                Ok(None) if self.invite_required => Err("Enter the invitation code you were given".to_string()),
                Ok(_) => Ok(()),
                Err(problem) => Err(problem),
            },
            "reg-confirm-password" => {
                if self.confirm.is_empty() {
                    Err("Enter your password again".to_string())
                } else if self.confirm != self.password {
                    Err("The two passwords do not match".to_string())
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }
}

#[function_component(RegisterPage)]
pub fn register_page() -> Html {
    // Who may register is read before the form is offered, and followed.
    crate::components::status::use_status();
    use_effect_with((), |_| {
        // Arriving from another page with a status already known: read it
        // again, so the form matches the mode as it is now. (With none
        // known, `use_status` has just asked.)
        if crate::services::status_service::status().is_some() {
            crate::services::status_service::refresh();
        }
    });
    let mode = crate::services::status_service::registration();
    let invite_required = mode == Some(crate::services::status_service::Registration::Invite);
    let closed = mode == Some(crate::services::status_service::Registration::Closed);
    let form = use_state(RegisterForm::default);
    let errors = use_state(HashMap::<&'static str, String>::new);
    let loading = use_state(|| false);
    let focus = use_focus_request();

    // Typing clears that field's error; leaving a filled field validates it.
    let edit = |field: &'static str, apply: fn(&mut RegisterForm, String)| {
        let (form, errors) = (form.clone(), errors.clone());
        Callback::from(move |value: String| {
            let mut next = (*form).clone();
            apply(&mut next, value);
            form.set(next);
            if errors.contains_key(field) || errors.contains_key("form") {
                let mut remaining = (*errors).clone();
                remaining.remove(field);
                remaining.remove("form");
                errors.set(remaining);
            }
        })
    };
    let blur = |field: &'static str, is_empty: fn(&RegisterForm) -> bool| {
        let (form, errors) = (form.clone(), errors.clone());
        Callback::from(move |_| {
            if is_empty(&form) {
                return;
            }
            let mut next = (*errors).clone();
            match form.check(field) {
                Ok(()) => next.remove(field),
                Err(message) => next.insert(field, message),
            };
            if next != *errors {
                errors.set(next);
            }
        })
    };

    let on_submit = {
        let (form, errors, loading, focus) =
            (form.clone(), errors.clone(), loading.clone(), focus.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *loading {
                return;
            }
            let checked = RegisterForm { invite_required, ..(*form).clone() };
            let found: HashMap<&'static str, String> = REGISTER_FIELDS
                .iter()
                .filter_map(|field| checked.check(field).err().map(|message| (*field, message)))
                .collect();
            if let Some(first) = REGISTER_FIELDS.iter().find(|field| found.contains_key(*field)) {
                errors.set(found);
                request_focus(&focus, first);
                return;
            }

            loading.set(true);
            errors.set(HashMap::new());
            let data = (*form).clone();
            let (errors, loading, focus) = (errors.clone(), loading.clone(), focus.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = auth_service::register(
                    &data.username,
                    &data.email,
                    &data.password,
                    &data.display_name,
                    // Checked above; left out entirely when empty.
                    auth_service::invite_code(&data.invite).ok().flatten().as_deref(),
                )
                .await;
                // On success the shell's route guard leaves this page.
                if let Err(error) = result {
                    let (field, message) = register_failure(&error);
                    errors.set(HashMap::from([(field, message)]));
                    loading.set(false);
                    request_focus(&focus, if field == "form" { "register-error" } else { field });
                }
            });
        })
    };

    html! {
        <div class="auth-page">
            <div class="auth-container">
                <div class="auth-header">
                    <h1 class="auth-title">{"Create account"}</h1>
                    <p class="auth-subtitle">{"Free to play, with a bankroll of play chips"}</p>
                </div>

                if let Some(error) = errors.get("form") {
                    <p class="error-banner" id="register-error" role="alert" tabindex="-1">{error}</p>
                }

                if closed {
                    // No new accounts for now: no form. Signing in and
                    // account recovery stay.
                    <div class="auth-closed" id="register-closed" role="status">
                        <p>{crate::services::status_service::explain("REGISTRATION_CLOSED").unwrap_or_default()}</p>
                        <p class="auth-closed-links">
                            <Link<AppRoute> to={AppRoute::Login} classes="auth-button auth-button-link">{"Sign in"}</Link<AppRoute>>
                        </p>
                        <p class="auth-footer-text">
                            <Link<AppRoute> to={AppRoute::ForgotPassword} classes="auth-link">{"Forgot your password?"}</Link<AppRoute>>
                        </p>
                    </div>
                } else {
                <form class="auth-form" onsubmit={on_submit} novalidate=true>
                    if invite_required {
                        <p class="auth-mode-note" id="register-invite-note" role="note">
                            {"Registration is by invitation for now. You need the code you were given."}
                        </p>
                    }
                    <FormField
                        id="reg-invite"
                        label="Invitation code"
                        placeholder="32 characters"
                        autocomplete="off"
                        hint={ if invite_required {
                            "Paste the code exactly as you received it: 32 characters, digits and the letters a to f.".to_string()
                        } else {
                            "Only if you were given one: 32 characters, digits and the letters a to f. Leave empty otherwise. Anyone can register for now: a code that is unknown, expired or used up does not stop you, it just adds nothing to the account.".to_string()
                        } }
                        value={form.invite.clone()}
                        on_input={edit("reg-invite", |form, value| form.invite = value)}
                        on_blur={blur("reg-invite", |form| form.invite.trim().is_empty())}
                        error={errors.get("reg-invite").cloned()}
                        disabled={*loading}
                        required={invite_required}
                        optional={!invite_required}
                    />
                    <FormField
                        id="reg-username"
                        label="Username"
                        placeholder="Choose a username"
                        autocomplete="username"
                        hint={format!(
                            "{}-{} characters: letters, numbers, _ and -. This is the name other players see.",
                            validation::USERNAME_MIN, validation::USERNAME_MAX
                        )}
                        maxlength={validation::USERNAME_MAX}
                        value={form.username.clone()}
                        on_input={edit("reg-username", |form, value| form.username = value)}
                        on_blur={blur("reg-username", |form| form.username.is_empty())}
                        error={errors.get("reg-username").cloned()}
                        disabled={*loading}
                        required=true
                        autofocus=true
                    />
                    <FormField
                        id="reg-email"
                        label="Email"
                        input_type="email"
                        placeholder="Enter your email"
                        autocomplete="email"
                        value={form.email.clone()}
                        on_input={edit("reg-email", |form, value| form.email = value)}
                        on_blur={blur("reg-email", |form| form.email.is_empty())}
                        error={errors.get("reg-email").cloned()}
                        disabled={*loading}
                        required=true
                    />
                    <FormField
                        id="reg-display-name"
                        label="Display name"
                        optional=true
                        placeholder="Shown on your profile"
                        autocomplete="nickname"
                        hint={"Letters, numbers, spaces, _ and -. Shown on your profile; you can change it later. Leave empty to use your username.".to_string()}
                        maxlength={validation::USERNAME_MAX}
                        value={form.display_name.clone()}
                        on_input={edit("reg-display-name", |form, value| form.display_name = value)}
                        on_blur={blur("reg-display-name", |form| form.display_name.is_empty())}
                        error={errors.get("reg-display-name").cloned()}
                        disabled={*loading}
                    />
                    <FormField
                        id="reg-password"
                        label="Password"
                        input_type="password"
                        placeholder="Choose a strong password"
                        autocomplete="new-password"
                        hint={format!("{}.", validation::STRONG_PASSWORD_HINT)}
                        maxlength={validation::STRONG_PASSWORD_MAX}
                        value={form.password.clone()}
                        on_input={edit("reg-password", |form, value| form.password = value)}
                        on_blur={blur("reg-password", |form| form.password.is_empty())}
                        error={errors.get("reg-password").cloned()}
                        disabled={*loading}
                        required=true
                    />
                    <FormField
                        id="reg-confirm-password"
                        label="Confirm password"
                        input_type="password"
                        placeholder="Confirm your password"
                        autocomplete="new-password"
                        value={form.confirm.clone()}
                        on_input={edit("reg-confirm-password", |form, value| form.confirm = value)}
                        on_blur={blur("reg-confirm-password", |form| form.confirm.is_empty())}
                        error={errors.get("reg-confirm-password").cloned()}
                        disabled={*loading}
                        required=true
                    />

                    <button type="submit" class="auth-button" disabled={*loading} aria-busy={if *loading { "true" } else { "false" }}>
                        if *loading {
                            <span class="button-spinner" aria-hidden="true"></span>
                            {"Creating account…"}
                        } else {
                            {"Create account"}
                        }
                    </button>
                </form>
                }

                <p class="auth-footer-text">
                    {"Already have an account? "}
                    <Link<AppRoute> to={AppRoute::Login} classes="auth-link">{"Sign in"}</Link<AppRoute>>
                </p>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(message: &str) -> PokerError {
        PokerError::AuthenticationError(message.to_string())
    }

    fn other(message: &str) -> PokerError {
        PokerError::GameError(message.to_string())
    }

    #[test]
    fn login_errors_point_at_the_right_field() {
        assert_eq!(login_failure(&auth("User not found")).0, "username");
        assert_eq!(login_failure(&auth("Invalid password")).0, "password");
        let (field, message) = login_failure(&PokerError::NetworkError("fetch failed".to_string()));
        assert_eq!((field, message.as_str()), ("form", NETWORK_DOWN_MESSAGE));
        assert_eq!(login_failure(&other("Invalid request body")), ("form", "Invalid request body".to_string()));
    }

    #[test]
    fn register_errors_point_at_the_right_field() {
        assert_eq!(register_failure(&other("Username already exists")).0, "reg-username");
        assert_eq!(register_failure(&other("Email already exists")).0, "reg-email");
        assert_eq!(register_failure(&other("Invalid email format")).0, "reg-email");
        assert_eq!(
            register_failure(&other("Password must be at least 6 characters long")).0,
            "reg-password"
        );
        assert_eq!(register_failure(&other("Database not available")).0, "form");
        assert_eq!(
            register_failure(&PokerError::NetworkError("down".to_string())).1,
            NETWORK_DOWN_MESSAGE
        );
    }
}
