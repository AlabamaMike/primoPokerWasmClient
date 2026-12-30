// `/feedback`: tell the team what is broken, what could be better or how
// playing here feels (`POST /api/feedback`).
//
// Only what the player writes is sent: a category, the part of the game, an
// optional rating, a subject and a message. Nothing is attached by the
// client: no cards, no table or browser state, no tokens, no logs. Every
// accepted feedback opens one support case, so the form never sends twice by
// itself: when the answer is lost, the case list is read before sending
// again is offered. The draft lives in memory only, and only for the
// signed-in account.
use std::cell::RefCell;
use std::collections::HashMap;

use gloo_events::EventListener;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;
use yew_router::prelude::*;

use super::TextArea;
use crate::components::auth::{use_focus_request, FormField};
use crate::services::api;
use crate::services::auth_service;
use crate::services::support_service::{self, Feedback, FeedbackRefusal};
use crate::types::AppRoute;

thread_local! {
    /// The unsent draft and whose it is. Never written to storage.
    static DRAFT: RefCell<Option<(String, Feedback)>> = const { RefCell::new(None) };
    static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn account() -> Option<String> {
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

/// The draft of the signed-in account, if it has one. A draft that belongs
/// to anyone else is dropped.
fn draft() -> Feedback {
    let me = account();
    DRAFT.with(|draft| {
        let mut draft = draft.borrow_mut();
        match (&*draft, &me) {
            (Some((owner, kept)), Some(me)) if owner == me => kept.clone(),
            _ => {
                *draft = None;
                Feedback::default()
            }
        }
    })
}

fn keep(feedback: &Feedback) {
    let me = account();
    DRAFT.with(|draft| {
        *draft.borrow_mut() = match me {
            Some(me) if !feedback.is_empty() => Some((me, feedback.clone())),
            _ => None,
        }
    });
}

/// Once per page load: drop the draft as soon as the session ends or
/// another account signs in, whether or not this page is open.
fn watch_session() {
    if WATCHING.with(|watching| watching.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    EventListener::new(&window, api::SESSION_EVENT, |_| {
        let me = account();
        DRAFT.with(|draft| {
            let mut draft = draft.borrow_mut();
            if draft.as_ref().map(|(owner, _)| owner) != me.as_ref() {
                *draft = None;
            }
        });
    })
    .forget();
}

#[derive(Clone, PartialEq)]
enum Phase {
    Editing,
    Sending,
    /// No answer came back: the case list is being read.
    Checking,
    /// The list was read and the feedback is not there: it may be sent again.
    NotArrived,
    /// The list could not be read: sending again is not offered yet.
    CannotCheck,
    /// Accepted: the support case it opened. `found` when it was discovered
    /// in the case list after a lost answer.
    Sent { case: String, found: bool },
}

fn field_id(field: &str) -> &'static str {
    match field {
        "category" => "fb-category",
        "area" => "fb-area",
        "rating" => "fb-rating-none",
        "subject" => "fb-subject",
        _ => "fb-message",
    }
}

/// What to say for a refusal, and the field it belongs to (if one).
fn refusal_text(refusal: &FeedbackRefusal) -> (Option<&'static str>, String) {
    match refusal {
        FeedbackRefusal::Field(field) => (
            Some(*field),
            match *field {
                "category" => "The server did not accept this kind of feedback. Choose one from the list.",
                "area" => "The server did not accept this part of the game. Choose one from the list.",
                "rating" => "The server did not accept this rating. Choose 1 to 5, or no rating.",
                "subject" => "The server did not accept this subject. Use 3 to 100 characters.",
                _ => "The server did not accept this message. Use 1 to 2,000 characters.",
            }
            .to_string(),
        ),
        FeedbackRefusal::Body => (None, "The server did not accept this feedback as it was sent. Nothing was saved. Check each field and send it again.".to_string()),
        FeedbackRefusal::DailyLimit(wait) => (
            None,
            format!(
                "You have opened 10 support cases in the last 24 hours, and feedback counts towards that limit. Nothing was sent; your text is kept here while you stay signed in. Try again {}.",
                wait.map(support_service::wait_text).unwrap_or_else(|| "later".to_string())
            ),
        ),
        FeedbackRefusal::TooLarge => (Some("message"), "This is more than the server takes in one message. Shorten it and send again.".to_string()),
        FeedbackRefusal::SignedOut => (None, "Your session has ended, so nothing was sent. Sign in again to send feedback.".to_string()),
        FeedbackRefusal::Paused(text) => (None, format!("{} Nothing was sent; your text is kept here while you stay signed in.", text)),
        FeedbackRefusal::Unknown => (None, String::new()),
        FeedbackRefusal::Other(message) => (None, if message.trim().is_empty() { "The feedback could not be sent.".to_string() } else { message.clone() }),
    }
}

#[function_component(FeedbackPage)]
pub fn feedback_page() -> Html {
    let form = use_state(draft);
    let errors = use_state(HashMap::<&'static str, String>::new);
    let failure = use_state(|| None::<String>);
    let phase = use_state(|| Phase::Editing);
    // When the last attempt was sent, to find its case after a lost answer.
    let sent_at = use_mut_ref(|| 0.0f64);
    let focus = use_focus_request();
    use_effect_with((), |_| watch_session());

    let busy = matches!(*phase, Phase::Sending | Phase::Checking);
    let locked = busy || *phase == Phase::CannotCheck;

    let edit = |field: &'static str, apply: fn(&mut Feedback, String)| {
        let (form, errors, failure, phase) = (form.clone(), errors.clone(), failure.clone(), phase.clone());
        Callback::from(move |value: String| {
            let mut next = (*form).clone();
            apply(&mut next, value);
            keep(&next);
            form.set(next);
            if errors.contains_key(field) {
                let mut remaining = (*errors).clone();
                remaining.remove(field);
                errors.set(remaining);
            }
            failure.set(None);
            if *phase == Phase::NotArrived {
                phase.set(Phase::Editing);
            }
        })
    };
    let on_category = edit("category", |form, value| form.category = value).reform(|event: Event| event.target_unchecked_into::<HtmlSelectElement>().value());
    let on_area = edit("area", |form, value| form.area = value).reform(|event: Event| event.target_unchecked_into::<HtmlSelectElement>().value());
    let on_rating = edit("rating", |form, value| form.rating = value.parse::<u8>().ok().filter(|rating| (1..=5).contains(rating)))
        .reform(|event: Event| event.target_unchecked_into::<HtmlInputElement>().value());

    // Read the case list to learn whether a feedback with a lost answer arrived.
    let check = {
        let (form, phase, sent_at) = (form.clone(), phase.clone(), sent_at.clone());
        Callback::from(move |_: ()| {
            phase.set(Phase::Checking);
            let (feedback, phase, since) = ((*form).clone(), phase.clone(), *sent_at.borrow());
            let form = form.clone();
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::find_feedback_case(&feedback, since).await {
                    Ok(Some(case)) => {
                        keep(&Feedback::default());
                        form.set(Feedback::default());
                        phase.set(Phase::Sent { case: case.id, found: true });
                    }
                    Ok(None) => phase.set(Phase::NotArrived),
                    Err(_) => phase.set(Phase::CannotCheck),
                }
            });
        })
    };

    let on_submit = {
        let (form, errors, failure, phase, focus, sent_at, check) =
            (form.clone(), errors.clone(), failure.clone(), phase.clone(), focus.clone(), sent_at.clone(), check.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if !matches!(*phase, Phase::Editing | Phase::NotArrived) {
                return;
            }
            let problems = form.problems();
            if let Some((first, _)) = problems.first() {
                let first = field_id(first);
                errors.set(problems.into_iter().collect());
                focus.set((focus.0.wrapping_add(1), Some(first)));
                return;
            }
            errors.set(HashMap::new());
            failure.set(None);
            phase.set(Phase::Sending);
            *sent_at.borrow_mut() = js_sys::Date::now();
            let feedback = (*form).clone();
            let (form, errors, failure, phase, focus, check) = (form.clone(), errors.clone(), failure.clone(), phase.clone(), focus.clone(), check.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::submit_feedback(&feedback).await {
                    Ok(receipt) => {
                        keep(&Feedback::default());
                        form.set(Feedback::default());
                        phase.set(Phase::Sent { case: receipt.id, found: false });
                    }
                    // Not known whether a case was opened: look before
                    // offering to send again.
                    Err(FeedbackRefusal::Unknown) => check.emit(()),
                    Err(refusal) => {
                        let (field, text) = refusal_text(&refusal);
                        match field {
                            Some(field) => {
                                errors.set(HashMap::from([(field, text)]));
                                focus.set((focus.0.wrapping_add(1), Some(field_id(field))));
                            }
                            None => {
                                failure.set(Some(text));
                                focus.set((focus.0.wrapping_add(1), Some("fb-failure")));
                            }
                        }
                        phase.set(Phase::Editing);
                    }
                }
            });
        })
    };

    let on_again = {
        let (phase, errors, failure) = (phase.clone(), errors.clone(), failure.clone());
        Callback::from(move |_: MouseEvent| {
            errors.set(HashMap::new());
            failure.set(None);
            phase.set(Phase::Editing);
        })
    };

    if let Phase::Sent { case, found } = &*phase {
        return html! {
            <div class="sp-page sp-new fb-page">
                <h1>{"Feedback"}</h1>
                <div class="fb-sent" id="fb-sent" role="status" data-found={found.to_string()}>
                    <h2>{ if *found { "Your feedback did arrive" } else { "Thank you. Your feedback was sent" } }</h2>
                    <p>
                        { if *found {
                            "No answer came back when you sent it, but your case list shows it arrived. It was not sent a second time. "
                        } else { "" } }
                        {"It opened a support conversation, where staff can answer and you can add to it."}
                    </p>
                    <div class="sp-actions">
                        <Link<AppRoute> to={AppRoute::SupportCase { id: case.clone() }} classes="btn btn-primary">
                            <span id="fb-open-case">{"Open the conversation"}</span>
                        </Link<AppRoute>>
                        <button type="button" class="btn btn-secondary" id="fb-again" onclick={on_again}>{"Send more feedback"}</button>
                    </div>
                </div>
            </div>
        };
    }

    let category_help = support_service::FEEDBACK_CATEGORIES
        .iter()
        .find(|(wire, ..)| *wire == form.category)
        .map_or("Choose the one that fits best.", |(_, _, help)| *help);
    let select_error = |field: &'static str, id: &'static str| {
        errors.get(field).map(|error| html! { <p class="error-text" id={format!("{}-error", id)} role="alert">{error}</p> })
    };
    let on_check = check.reform(|_: MouseEvent| ());

    html! {
        <div class="sp-page sp-new fb-page">
            <Link<AppRoute> to={AppRoute::Support} classes="sp-back">{"← My cases"}</Link<AppRoute>>
            <h1>{"Feedback"}</h1>
            <p class="sp-sub fb-intro">
                {"Tell us what is broken, what could be better or how playing here feels. Staff read every message and can answer in a support conversation."}
            </p>
            <p class="fb-privacy" id="fb-privacy" role="note">
                {"Only what you write below is sent. Nothing is added automatically: no cards, no table or browser details, no logs. Do not include passwords or codes."}
            </p>
            <form class="sp-form" onsubmit={on_submit} novalidate=true>
                <div class="form-group">
                    <label for="fb-category" class="form-label">{"What kind of feedback is it?"}</label>
                    <select id="fb-category" class={classes!("form-input", errors.contains_key("category").then_some("error"))}
                        onchange={on_category} disabled={locked} aria-describedby="fb-category-hint"
                        aria-invalid={errors.contains_key("category").then_some("true")}>
                        <option value="" selected={form.category.is_empty()} disabled=true>{"Choose…"}</option>
                        { for support_service::FEEDBACK_CATEGORIES.iter().map(|(wire, label, _)| html! {
                            <option value={*wire} selected={*wire == form.category}>{*label}</option>
                        }) }
                    </select>
                    <p class="field-hint" id="fb-category-hint">{category_help}</p>
                    { select_error("category", "fb-category") }
                </div>
                <div class="form-group">
                    <label for="fb-area" class="form-label">{"Which part of the game?"}</label>
                    <select id="fb-area" class={classes!("form-input", errors.contains_key("area").then_some("error"))}
                        onchange={on_area} disabled={locked} aria-invalid={errors.contains_key("area").then_some("true")}>
                        <option value="" selected={form.area.is_empty()} disabled=true>{"Choose…"}</option>
                        { for support_service::FEEDBACK_AREAS.iter().map(|(wire, label)| html! {
                            <option value={*wire} selected={*wire == form.area}>{*label}</option>
                        }) }
                    </select>
                    { select_error("area", "fb-area") }
                </div>
                <fieldset class="form-group fb-rating" id="fb-rating" disabled={locked}>
                    <legend class="form-label">{"Rating"}<span class="form-optional">{" (optional)"}</span></legend>
                    <div class="fb-rating-options">
                        <label class="fb-rating-option" for="fb-rating-none">
                            <input type="radio" name="fb-rating" id="fb-rating-none" value="" checked={form.rating.is_none()} onchange={on_rating.clone()} />
                            <span>{"No rating"}</span>
                        </label>
                        { for (1u8..=5).map(|rating| {
                            let id = format!("fb-rating-{}", rating);
                            html! {
                                <label class="fb-rating-option" for={id.clone()}>
                                    <input type="radio" name="fb-rating" id={id} value={rating.to_string()}
                                        checked={form.rating == Some(rating)} onchange={on_rating.clone()} />
                                    <span>{rating}</span>
                                </label>
                            }
                        }) }
                    </div>
                    <p class="field-hint">{"1 is poor, 5 is excellent."}</p>
                    { select_error("rating", "fb-rating") }
                </fieldset>
                <FormField
                    id="fb-subject"
                    label="Subject"
                    autocomplete="off"
                    hint={format!("{} to {} characters.", support_service::FEEDBACK_SUBJECT_MIN, support_service::FEEDBACK_SUBJECT_MAX)}
                    value={form.subject.clone()}
                    on_input={edit("subject", |form, value| form.subject = value)}
                    error={errors.get("subject").cloned()}
                    disabled={locked}
                    required=true
                />
                <TextArea
                    id="fb-message"
                    label="Message"
                    value={form.message.clone()}
                    on_input={edit("message", |form, value| form.message = value)}
                    max={support_service::FEEDBACK_MESSAGE_MAX}
                    rows={8}
                    error={errors.get("message").cloned()}
                    disabled={locked}
                    hint={"Read it through before you send it.".to_string()}
                />
                if let Some(failure) = &*failure {
                    <p class="error-banner" id="fb-failure" role="alert" tabindex="-1">{failure}</p>
                }
                { match &*phase {
                    Phase::Checking => html! {
                        <p class="fb-unsure" id="fb-checking" role="status">
                            {"No answer came back. Checking your cases to see whether it arrived, before anything is sent again…"}
                        </p>
                    },
                    Phase::NotArrived => html! {
                        <p class="fb-unsure" id="fb-not-arrived" role="alert">
                            {"No answer came back, and your case list shows that this feedback did not arrive. Your text is still here; send it again when you are ready."}
                        </p>
                    },
                    Phase::CannotCheck => html! {
                        <div class="fb-unsure" id="fb-cannot-check" role="alert">
                            <p>
                                {"No answer came back, and your cases could not be read either, so it is not known whether this feedback arrived. Sending it again now could open a second case. Your text is kept here while you stay signed in."}
                            </p>
                            <div class="sp-actions">
                                <button type="button" class="btn btn-secondary" id="fb-check" onclick={on_check}>{"Check again"}</button>
                                <Link<AppRoute> to={AppRoute::Support} classes="btn-link">{"Look at my cases"}</Link<AppRoute>>
                            </div>
                        </div>
                    },
                    _ => html! {},
                } }
                <div class="sp-actions">
                    <button type="submit" class="btn btn-primary" id="fb-submit" disabled={locked}>
                        { match &*phase {
                            Phase::Sending => "Sending…",
                            Phase::Checking => "Checking…",
                            Phase::NotArrived => "Send again",
                            _ => "Send feedback",
                        } }
                    </button>
                    <Link<AppRoute> to={AppRoute::Support} classes="btn btn-secondary">{"Cancel"}</Link<AppRoute>>
                </div>
                <p class="sp-sub">
                    {"Each feedback opens one support case and counts towards the limit of 10 cases in 24 hours. For a problem with your account or chips, or to report a player, "}
                    <Link<AppRoute> to={AppRoute::SupportNew} classes="auth-link">{"open a case"}</Link<AppRoute>>
                    {" instead."}
                </p>
            </form>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_has_plain_words_and_the_right_field() {
        for field in support_service::FEEDBACK_FIELDS {
            let (bound, text) = refusal_text(&FeedbackRefusal::Field(field));
            assert_eq!(bound, Some(field));
            assert!(text.starts_with("The server did not accept"), "{}", text);
        }
        assert_eq!(refusal_text(&FeedbackRefusal::Body).0, None);
        let (field, text) = refusal_text(&FeedbackRefusal::DailyLimit(Some(7_200)));
        assert_eq!(field, None);
        assert!(text.contains("10 support cases") && text.contains("in about 2 hours") && text.contains("Nothing was sent"), "{}", text);
        assert!(refusal_text(&FeedbackRefusal::DailyLimit(None)).1.contains("Try again later"));
        assert_eq!(refusal_text(&FeedbackRefusal::TooLarge).0, Some("message"));
        assert!(refusal_text(&FeedbackRefusal::Paused("Maintenance is in progress.")).1.starts_with("Maintenance is in progress. Nothing was sent"));
        assert!(refusal_text(&FeedbackRefusal::SignedOut).1.contains("Sign in again"));
        assert_eq!(refusal_text(&FeedbackRefusal::Other("  ".into())).1, "The feedback could not be sent.");
        assert_eq!(field_id("rating"), "fb-rating-none");
    }
}
