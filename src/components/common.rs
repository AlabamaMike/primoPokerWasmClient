// Common UI components used throughout the application
use yew::prelude::*;
use yew_router::prelude::*;

use crate::services::auth_service;
use crate::types::{AppRoute, User};
use crate::utils::format;

// Header Component
#[derive(Properties, PartialEq)]
pub struct HeaderProps {
    /// The signed-in user, kept current by the app shell.
    pub user: Option<User>,
}

#[function_component(Header)]
pub fn header(props: &HeaderProps) -> Html {
    // Registration closed: the sign-up link goes, sign-in stays.
    crate::components::status::use_status();
    let registration_closed =
        crate::services::status_service::registration() == Some(crate::services::status_service::Registration::Closed);
    let navigator = use_navigator();
    let route = use_route::<AppRoute>();
    let signing_out = use_state(|| false);
    // Phone widths: the page links sit in a menu that opens from the bar.
    let menu_open = use_state(|| false);
    {
        let menu_open = menu_open.clone();
        use_effect_with(route.clone(), move |_| menu_open.set(false));
    }
    let on_menu = {
        let menu_open = menu_open.clone();
        Callback::from(move |_: MouseEvent| menu_open.set(!*menu_open))
    };
    let on_menu_key = {
        let menu_open = menu_open.clone();
        Callback::from(move |event: KeyboardEvent| {
            if event.key() == "Escape" {
                menu_open.set(false);
            }
        })
    };

    let on_logout = {
        let signing_out = signing_out.clone();
        Callback::from(move |_| {
            if *signing_out {
                return;
            }
            signing_out.set(true);
            let navigator = navigator.clone();
            let signing_out = signing_out.clone();
            wasm_bindgen_futures::spawn_local(async move {
                // Ends the server session and clears the stored tokens and user.
                auth_service::logout().await;
                signing_out.set(false);
                if let Some(navigator) = navigator {
                    navigator.push(&AppRoute::Home);
                }
            });
        })
    };

    let nav_link = |to: AppRoute, label: &str| {
        let current = route.as_ref() == Some(&to)
            || (to == AppRoute::Tournaments && matches!(route, Some(AppRoute::Tournament { .. })))
            || (to == AppRoute::Clubs && matches!(route, Some(AppRoute::Club { .. })));
        html! {
            <Link<AppRoute> to={to} classes={classes!("nav-link", current.then_some("active"))}>
                {label.to_string()}
            </Link<AppRoute>>
        }
    };

    html! {
        <header class="app-header">
            <nav class="navbar" aria-label="Main">
                <Link<AppRoute> to={AppRoute::Home} classes="brand-link">
                    <img src="/assets/logos/primo-poker-icon.svg" alt="" class="brand-icon" width="36" height="36" />
                    <span class="brand-name">{"Primo Poker"}</span>
                </Link<AppRoute>>

                <div class="nav-links" onkeydown={on_menu_key}>
                    if let Some(user) = &props.user {
                        <button
                            type="button"
                            class="nav-toggle"
                            id="nav-toggle"
                            aria-expanded={if *menu_open { "true" } else { "false" }}
                            aria-controls="nav-menu"
                            onclick={on_menu}
                        >
                            <span class="nav-toggle-bars" aria-hidden="true"></span>
                            {"Menu"}
                        </button>
                        <div class={classes!("nav-menu", menu_open.then_some("open"))} id="nav-menu">
                            {nav_link(AppRoute::Lobby, "Lobby")}
                            {nav_link(AppRoute::Tournaments, "Tournaments")}
                            {nav_link(AppRoute::Clubs, "Clubs")}
                            {nav_link(AppRoute::Community, "Community")}
                            {nav_link(AppRoute::Hands, "Hands")}
                            {nav_link(AppRoute::Progress, "Progress")}
                            {nav_link(AppRoute::Rankings, "Rankings")}
                            {nav_link(AppRoute::Statistics, "Statistics")}
                            {nav_link(AppRoute::Support, "Support")}
                            {nav_link(AppRoute::Profile, "Profile")}
                        </div>
                        <crate::components::notifications::Bell />
                        <div class="header-user">
                            <Link<AppRoute> to={AppRoute::Profile} classes="header-user-name">
                                <span class="sr-only">{"Signed in as "}</span>
                                {&user.display_name}
                            </Link<AppRoute>>
                            // Only a balance read from the wallet is shown as the bankroll.
                            if user.wallet_known {
                                // Play chips, never money: a chip mark for the eye
                                // and the unit in words for screen readers.
                                <span class="header-bankroll" title="Bankroll, in play chips">
                                    <span class="sr-only">{"Bankroll "}</span>
                                    <span class="header-chip" aria-hidden="true"></span>
                                    <span class="header-bankroll-amount">{format::money(user.chips)}</span>
                                    <span class="sr-only">{" chips"}</span>
                                </span>
                            }
                            <button
                                type="button"
                                onclick={on_logout}
                                class="logout-btn"
                                disabled={*signing_out}
                            >
                                { if *signing_out { "Signing out…" } else { "Sign out" } }
                            </button>
                        </div>
                    } else {
                        {nav_link(AppRoute::Login, "Sign in")}
                        if !registration_closed {
                            <Link<AppRoute> to={AppRoute::Register} classes="nav-link nav-cta">
                                {"Create account"}
                            </Link<AppRoute>>
                        }
                    }
                </div>
            </nav>
        </header>
    }
}

// Footer Component
#[function_component(Footer)]
pub fn footer() -> Html {
    html! {
        <footer class="app-footer">
            <div class="footer-content">
                <p class="footer-brand">{"Primo Poker"}</p>
                <nav class="footer-links" aria-label="Footer">
                    <Link<AppRoute> to={AppRoute::Rules}>{"Poker rules"}</Link<AppRoute>>
                    <Link<AppRoute> to={AppRoute::Help}>{"Help"}</Link<AppRoute>>
                    <Link<AppRoute> to={AppRoute::Invite}>{"Invite friends"}</Link<AppRoute>>
                    <Link<AppRoute> to={AppRoute::Store}>{"Rewards store"}</Link<AppRoute>>
                    <Link<AppRoute> to={AppRoute::Feedback}>{"Feedback"}</Link<AppRoute>>
                </nav>
                <p class="footer-note">{"Play-chip poker. No real money is involved."}</p>
            </div>
        </footer>
    }
}

// Loading Spinner Component
#[derive(Properties, PartialEq)]
pub struct LoadingSpinnerProps {
    #[prop_or_default]
    pub message: Option<String>,
    #[prop_or(false)]
    pub fullscreen: bool,
}

#[function_component(LoadingSpinner)]
pub fn loading_spinner(props: &LoadingSpinnerProps) -> Html {
    let class = if props.fullscreen {
        "loading-spinner fullscreen"
    } else {
        "loading-spinner"
    };
    
    html! {
        <div class={class}>
            // Use the new poker chip loading animation
            <div class="loading-spinner-graphic"></div>
            
            if let Some(ref message) = props.message {
                <p class="loading-message">{message}</p>
            }
        </div>
    }
}

// Enhanced Button Component with variants
#[derive(Properties, PartialEq)]
pub struct ButtonProps {
    pub children: Children,
    #[prop_or_default]
    pub onclick: Option<Callback<MouseEvent>>,
    #[prop_or_default]
    pub disabled: bool,
    #[prop_or(ButtonType::Primary)]
    pub variant: ButtonType,
    #[prop_or(ButtonSize::Medium)]
    pub size: ButtonSize,
    #[prop_or_default]
    pub loading: bool,
    #[prop_or_default]
    pub full_width: bool,
    #[prop_or("button".to_string())]
    pub button_type: String,
    #[prop_or_default]
    pub class: Option<String>,
}

#[derive(Clone, PartialEq)]
pub enum ButtonType {
    Primary,
    Secondary,
    Success,
    Danger,
    Warning,
    Info,
    Light,
    Dark,
    Link,
}

#[derive(Clone, PartialEq)]
pub enum ButtonSize {
    Small,
    Medium,
    Large,
    ExtraLarge,
}

impl ButtonType {
    fn as_class(&self) -> &'static str {
        match self {
            ButtonType::Primary => "btn-primary",
            ButtonType::Secondary => "btn-secondary",
            ButtonType::Success => "btn-success",
            ButtonType::Danger => "btn-danger",
            ButtonType::Warning => "btn-warning",
            ButtonType::Info => "btn-info",
            ButtonType::Light => "btn-light",
            ButtonType::Dark => "btn-dark",
            ButtonType::Link => "btn-link",
        }
    }
}

impl ButtonSize {
    fn as_class(&self) -> &'static str {
        match self {
            ButtonSize::Small => "btn-sm",
            ButtonSize::Medium => "btn-md",
            ButtonSize::Large => "btn-lg",
            ButtonSize::ExtraLarge => "btn-xl",
        }
    }
}

#[function_component(Button)]
pub fn button(props: &ButtonProps) -> Html {
    let mut classes = vec!["btn", props.variant.as_class(), props.size.as_class()];
    
    if let Some(ref class) = props.class {
        classes.push(class);
    }
    
    if props.disabled || props.loading {
        classes.push("btn-disabled");
    }
    
    if props.full_width {
        classes.push("btn-full-width");
    }
    
    if props.loading {
        classes.push("btn-loading");
    }
    
    let class_str = classes.join(" ");
    
    html! {
        <button
            class={class_str}
            onclick={props.onclick.clone()}
            disabled={props.disabled || props.loading}
            type={props.button_type.clone()}
        >
            if props.loading {
                <span class="btn-spinner"></span>
            }
            <span class="btn-content">
                {for props.children.iter()}
            </span>
        </button>
    }
}

// Input Field Component
#[derive(Properties, PartialEq)]
pub struct InputFieldProps {
    pub name: String,
    pub label: String,
    pub input_type: String,
    pub value: String,
    pub onchange: Callback<String>,
    #[prop_or_default]
    pub placeholder: Option<String>,
    #[prop_or_default]
    pub required: bool,
    #[prop_or_default]
    pub disabled: bool,
    #[prop_or_default]
    pub error: Option<String>,
}

#[function_component(InputField)]
pub fn input_field(props: &InputFieldProps) -> Html {
    let onchange = {
        let callback = props.onchange.clone();
        Callback::from(move |e: Event| {
            let input: web_sys::HtmlInputElement = e.target_unchecked_into();
            callback.emit(input.value());
        })
    };
    
    let input_class = if props.error.is_some() {
        "form-input error"
    } else {
        "form-input"
    };
    
    html! {
        <div class="form-field">
            <label for={props.name.clone()} class="form-label">
                {&props.label}
                if props.required {
                    <span class="required">{"*"}</span>
                }
            </label>
            
            <input
                id={props.name.clone()}
                name={props.name.clone()}
                type={props.input_type.clone()}
                class={input_class}
                value={props.value.clone()}
                placeholder={props.placeholder.clone().unwrap_or_default()}
                required={props.required}
                disabled={props.disabled}
                onchange={onchange}
            />
            
            if let Some(ref error) = props.error {
                <div class="form-error">
                    {error}
                </div>
            }
        </div>
    }
}

// Modal Component
#[derive(Properties, PartialEq)]
pub struct ModalProps {
    pub children: Children,
    pub is_open: bool,
    pub on_close: Callback<()>,
    #[prop_or_default]
    pub title: Option<String>,
    #[prop_or(true)]
    pub closable: bool,
}

#[function_component(Modal)]
pub fn modal(props: &ModalProps) -> Html {
    let on_backdrop_click = {
        let on_close = props.on_close.clone();
        Callback::from(move |e: MouseEvent| {
            e.prevent_default();
            on_close.emit(());
        })
    };
    
    let on_content_click = Callback::from(|e: MouseEvent| {
        e.stop_propagation();
    });
    
    if !props.is_open {
        return html! {};
    }
    
    html! {
        <div class="modal-overlay" onclick={on_backdrop_click}>
            <div class="modal-content" onclick={on_content_click}>
                if props.closable {
                    <button class="modal-close" onclick={props.on_close.reform(|_| ())}>
                        {"×"}
                    </button>
                }
                
                if let Some(ref title) = props.title {
                    <div class="modal-header">
                        <h2>{title}</h2>
                    </div>
                }
                
                <div class="modal-body">
                    {for props.children.iter()}
                </div>
            </div>
        </div>
    }
}

// Toast Notification System
#[derive(Clone, PartialEq)]
pub struct Toast {
    pub id: String,
    pub message: String,
    pub toast_type: ToastType,
    pub duration: Option<u32>, // Duration in milliseconds, None for persistent
}

#[derive(Clone, PartialEq)]
pub enum ToastType {
    Success,
    Error,
    Warning,
    Info,
}

impl ToastType {
    fn as_class(&self) -> &'static str {
        match self {
            ToastType::Success => "toast-success",
            ToastType::Error => "toast-error",
            ToastType::Warning => "toast-warning",
            ToastType::Info => "toast-info",
        }
    }
    
    fn icon(&self) -> &'static str {
        match self {
            ToastType::Success => "✓",
            ToastType::Error => "✕",
            ToastType::Warning => "⚠",
            ToastType::Info => "ℹ",
        }
    }
}

#[derive(Properties, PartialEq)]
pub struct ToastContainerProps {
    pub toasts: Vec<Toast>,
    pub on_dismiss: Callback<String>, // Toast ID to dismiss
}

#[function_component(ToastContainer)]
pub fn toast_container(props: &ToastContainerProps) -> Html {
    html! {
        <div class="toast-container">
            {for props.toasts.iter().map(|toast| {
                let toast_id = toast.id.clone();
                let on_dismiss = {
                    let callback = props.on_dismiss.clone();
                    let id = toast_id.clone();
                    Callback::from(move |_| callback.emit(id.clone()))
                };
                
                html! {
                    <div key={toast.id.clone()} class={format!("toast {}", toast.toast_type.as_class())}>
                        <div class="toast-icon">
                            {toast.toast_type.icon()}
                        </div>
                        <div class="toast-content">
                            <span class="toast-message">{&toast.message}</span>
                        </div>
                        <button class="toast-close" onclick={on_dismiss}>
                            {"×"}
                        </button>
                    </div>
                }
            })}
        </div>
    }
}

// Badge Component
#[derive(Properties, PartialEq)]
pub struct BadgeProps {
    pub children: Children,
    #[prop_or(BadgeType::Primary)]
    pub variant: BadgeType,
    #[prop_or_default]
    pub outline: bool,
    #[prop_or_default]
    pub class: Option<String>,
}

#[derive(Clone, PartialEq)]
pub enum BadgeType {
    Primary,
    Secondary,
    Success,
    Danger,
    Warning,
    Info,
    Light,
    Dark,
}

impl BadgeType {
    fn as_class(&self) -> &'static str {
        match self {
            BadgeType::Primary => "badge-primary",
            BadgeType::Secondary => "badge-secondary",
            BadgeType::Success => "badge-success",
            BadgeType::Danger => "badge-danger",
            BadgeType::Warning => "badge-warning",
            BadgeType::Info => "badge-info",
            BadgeType::Light => "badge-light",
            BadgeType::Dark => "badge-dark",
        }
    }
}

#[function_component(Badge)]
pub fn badge(props: &BadgeProps) -> Html {
    let mut classes = vec!["badge", props.variant.as_class()];
    
    if props.outline {
        classes.push("badge-outline");
    }
    
    if let Some(ref class) = props.class {
        classes.push(class);
    }
    
    let class_str = classes.join(" ");
    
    html! {
        <span class={class_str}>
            {for props.children.iter()}
        </span>
    }
}

// Card Component
#[derive(Properties, PartialEq)]
pub struct CardProps {
    pub children: Children,
    #[prop_or_default]
    pub title: Option<String>,
    #[prop_or_default]
    pub subtitle: Option<String>,
    #[prop_or_default]
    pub class: Option<String>,
    #[prop_or_default]
    pub clickable: bool,
    #[prop_or_default]
    pub onclick: Option<Callback<MouseEvent>>,
}

#[function_component(Card)]
pub fn card(props: &CardProps) -> Html {
    let mut classes = vec!["card"];
    
    if props.clickable {
        classes.push("card-clickable");
    }
    
    if let Some(ref class) = props.class {
        classes.push(class);
    }
    
    let class_str = classes.join(" ");
    
    html! {
        <div class={class_str} onclick={props.onclick.clone()}>
            if props.title.is_some() || props.subtitle.is_some() {
                <div class="card-header">
                    if let Some(ref title) = props.title {
                        <h3 class="card-title">{title}</h3>
                    }
                    if let Some(ref subtitle) = props.subtitle {
                        <p class="card-subtitle">{subtitle}</p>
                    }
                </div>
            }
            <div class="card-body">
                {for props.children.iter()}
            </div>
        </div>
    }
}

// Enhanced Form Input Component
#[derive(Properties, PartialEq)]
pub struct EnhancedInputProps {
    #[prop_or_default]
    pub value: String,
    #[prop_or_default]
    pub placeholder: String,
    #[prop_or("text".to_string())]
    pub input_type: String,
    #[prop_or_default]
    pub disabled: bool,
    #[prop_or_default]
    pub required: bool,
    #[prop_or_default]
    pub error: bool,
    #[prop_or_default]
    pub oninput: Callback<InputEvent>,
    #[prop_or_default]
    pub onchange: Callback<Event>,
    #[prop_or_default]
    pub class: Option<String>,
    #[prop_or_default]
    pub id: String,
    #[prop_or_default]
    pub name: String,
}

#[function_component(EnhancedInput)]
pub fn enhanced_input(props: &EnhancedInputProps) -> Html {
    let mut classes = vec!["form-input"];
    if props.error {
        classes.push("error");
    }
    if let Some(ref class) = props.class {
        classes.push(class);
    }
    let class_str = classes.join(" ");

    html! {
        <input
            type={props.input_type.clone()}
            class={class_str}
            value={props.value.clone()}
            placeholder={props.placeholder.clone()}
            disabled={props.disabled}
            required={props.required}
            oninput={props.oninput.clone()}
            onchange={props.onchange.clone()}
            id={props.id.clone()}
            name={props.name.clone()}
        />
    }
}

// Skeleton Loading Component
#[derive(Properties, PartialEq)]
pub struct SkeletonProps {
    #[prop_or(100)]
    pub width: u32,
    #[prop_or(20)]
    pub height: u32,
    #[prop_or(false)]
    pub circle: bool,
    #[prop_or(1)]
    pub count: u32,
    #[prop_or_default]
    pub class: Option<String>,
}

#[function_component(Skeleton)]
pub fn skeleton(props: &SkeletonProps) -> Html {
    let mut classes = vec!["skeleton"];
    if props.circle {
        classes.push("skeleton-circle");
    }
    if let Some(ref class) = props.class {
        classes.push(class);
    }
    let class_str = classes.join(" ");

    let skeleton_style = format!(
        "width: {}px; height: {}px;",
        if props.circle { props.height } else { props.width },
        props.height
    );

    html! {
        <div class="skeleton-container">
            {for (0..props.count).map(|_| html! {
                <div class={class_str.clone()} style={skeleton_style.clone()}></div>
            })}
        </div>
    }
}

// Accessibility-enhanced components
#[derive(Properties, PartialEq)]
pub struct ScreenReaderOnlyProps {
    #[prop_or_default]
    pub children: Children,
}

#[function_component(ScreenReaderOnly)]
pub fn screen_reader_only(props: &ScreenReaderOnlyProps) -> Html {
    html! {
        <span class="sr-only">
            {for props.children.iter()}
        </span>
    }
}
