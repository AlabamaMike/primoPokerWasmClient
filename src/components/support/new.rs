// `/support/new`: open a help request, a player report or an appeal.
//
// Other pages link here with a query string: `kind=support|report|appeal`,
// `player=<uuid>` and `name=<username>` for the player a report is about,
// `game=<uuid>` for the hand it concerns. Ids from the query are checked to
// be UUIDs and are sent as given; the name is only ever shown as text.
use gloo_storage::{SessionStorage, Storage};
use serde_json::Value;
use web_sys::HtmlSelectElement;
use yew::prelude::*;
use yew_router::prelude::*;

use super::{describe, TextArea};
use crate::components::auth::{use_focus_request, FormField};
use crate::services::api::{self, Auth};
use crate::services::history_service::{self, HandRecord};
use crate::services::support_service::{self, CaseKind, NewCase};
use crate::services::auth_service;
use crate::types::AppRoute;
use crate::utils::{format, validation};

/// Where the app shell keeps the query of a `/support/new` link while the
/// visitor signs in (the route itself cannot carry it through the redirect).
pub const RETURN_QUERY_KEY: &str = "primo_poker_return_query";

/// What a link to this page asked for.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Prefill {
    pub kind: Option<CaseKind>,
    pub player: Option<String>,
    pub name: Option<String>,
    pub game: Option<String>,
}

fn decode(text: &str) -> String {
    let spaced = text.replace('+', " ");
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::decode_uri_component(&spaced)
            .ok()
            .and_then(|decoded| decoded.as_string())
            .unwrap_or(spaced)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        spaced.replace("%20", " ")
    }
}

/// Read the query string of a link to this page. Anything that is not what
/// it should be is dropped rather than trusted.
pub(crate) fn parse_prefill(query: &str) -> Prefill {
    let mut prefill = Prefill::default();
    let uuid = |text: &str| uuid::Uuid::parse_str(text).ok().map(|id| id.to_string());
    for pair in query.trim_start_matches('?').split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = decode(value);
        let value = value.trim();
        match key {
            "kind" => prefill.kind = CaseKind::from_wire(value),
            "player" => prefill.player = uuid(value),
            "game" => prefill.game = uuid(value),
            "name" => {
                let name: String = value.chars().filter(|c| !c.is_control()).take(40).collect();
                prefill.name = (!name.trim().is_empty()).then(|| name.trim().to_string());
            }
            _ => {}
        }
    }
    // A name without the player it names is of no use.
    if prefill.player.is_none() {
        prefill.name = None;
    }
    prefill
}

pub(crate) async fn profile_name(player_id: &str) -> Option<String> {
    let profile: Value = api::get(&format!("/api/profiles/{}", player_id), Auth::Bearer).await.ok()?;
    profile
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn hand_summary(hand: &HandRecord) -> String {
    let number = hand
        .hand_number
        .map(|number| format!("Hand #{}", format::chips(number as i64)))
        .unwrap_or_else(|| "A hand".to_string());
    let place = hand.recorded_title().map(|title| format!(" at {}", title)).unwrap_or_default();
    let time = hand
        .completed_text()
        .map(|text| format!(", {}", format::timestamp(&text)))
        .unwrap_or_default();
    format!("{}{}{}", number, place, time)
}

#[function_component(SupportNewPage)]
pub fn support_new_page() -> Html {
    let location = use_location();
    let navigator = use_navigator();
    let prefill = use_memo((), |_| {
        let query = location.as_ref().map(|location| location.query_str().to_string()).unwrap_or_default();
        let stashed = SessionStorage::get::<String>(RETURN_QUERY_KEY).ok();
        SessionStorage::delete(RETURN_QUERY_KEY);
        let query = if query.trim_start_matches('?').is_empty() { stashed.unwrap_or_default() } else { query };
        parse_prefill(&query)
    });
    let me = use_memo((), |_| auth_service::stored_user().map(|user| user.id.to_string()).unwrap_or_default());

    let kind = use_state(|| prefill.kind.unwrap_or(if prefill.player.is_some() { CaseKind::Report } else { CaseKind::Support }));
    let subject = use_state(String::new);
    let message = use_state(String::new);
    // The player a report is about: `(id, name)`.
    let target = use_state(|| prefill.player.clone().filter(|id| *id != *me).map(|id| (id, prefill.name.clone())));
    let game = use_state(|| prefill.game.clone());
    // The attached hand, once looked up (`None` inside: it cannot be shown).
    let hand = use_state(|| None::<Option<HandRecord>>);
    let errors = use_state(std::collections::HashMap::<&'static str, String>::new);
    let failure = use_state(|| None::<String>);
    let sending = use_state(|| false);
    let focus = use_focus_request();

    // Name the player when the link did not.
    {
        let target = target.clone();
        use_effect_with((), move |_| {
            if let Some((id, None)) = (*target).clone() {
                wasm_bindgen_futures::spawn_local(async move {
                    if let Some(name) = profile_name(&id).await {
                        target.set(Some((id, Some(name))));
                    }
                });
            }
        });
    }
    // Describe the attached hand, and learn who else was in it.
    {
        let hand = hand.clone();
        use_effect_with((*game).clone(), move |game| {
            if let Some(game) = game.clone() {
                wasm_bindgen_futures::spawn_local(async move {
                    hand.set(Some(history_service::fetch_hand(&game).await.ok().flatten()));
                });
            }
        });
    }
    // A hand names its players: use that for a target the link did not name.
    {
        let target = target.clone();
        use_effect_with((*hand).clone(), move |hand| {
            if let (Some(Some(hand)), Some((id, None))) = (hand, (*target).clone()) {
                if let Some(name) = hand.recorded_names().get(&id) {
                    target.set(Some((id, Some(name.clone()))));
                }
            }
        });
    }

    let clear = |key: &'static str| {
        let errors = errors.clone();
        move || {
            if errors.contains_key(key) {
                let mut remaining = (*errors).clone();
                remaining.remove(key);
                errors.set(remaining);
            }
        }
    };
    let on_kind = {
        let (kind, clear) = (kind.clone(), clear("case-target"));
        Callback::from(move |event: Event| {
            let select: HtmlSelectElement = event.target_unchecked_into();
            if let Some(chosen) = CaseKind::from_wire(&select.value()) {
                kind.set(chosen);
                clear();
            }
        })
    };
    let on_subject = {
        let (subject, clear) = (subject.clone(), clear("case-subject"));
        Callback::from(move |text: String| {
            subject.set(text);
            clear();
        })
    };
    let on_message = {
        let (message, clear) = (message.clone(), clear("case-message"));
        Callback::from(move |text: String| {
            message.set(text);
            clear();
        })
    };
    // Players of the attached hand other than me, to pick a report's target.
    let from_hand: Vec<(String, String)> = match &*hand {
        Some(Some(hand)) => {
            let names = hand.recorded_names();
            hand.players
                .iter()
                .filter(|player| player.id != *me)
                .filter_map(|player| names.get(&player.id).map(|name| (player.id.clone(), name.clone())))
                .collect()
        }
        _ => Vec::new(),
    };
    let on_pick = {
        let (target, from_hand, clear) = (target.clone(), from_hand.clone(), clear("case-target"));
        Callback::from(move |event: Event| {
            let select: HtmlSelectElement = event.target_unchecked_into();
            let chosen = select.value();
            target.set(from_hand.iter().find(|(id, _)| *id == chosen).map(|(id, name)| (id.clone(), Some(name.clone()))));
            clear();
        })
    };
    let on_drop_target = {
        let target = target.clone();
        Callback::from(move |_: MouseEvent| target.set(None))
    };
    let on_drop_game = {
        let (game, hand) = (game.clone(), hand.clone());
        Callback::from(move |_: MouseEvent| {
            game.set(None);
            hand.set(None);
        })
    };

    let on_submit = {
        let (kind, subject, message, target, game) = (kind.clone(), subject.clone(), message.clone(), target.clone(), game.clone());
        let (errors, failure, sending, focus) = (errors.clone(), failure.clone(), sending.clone(), focus.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *sending {
                return;
            }
            let mut found = std::collections::HashMap::new();
            if *kind == CaseKind::Report && target.is_none() {
                found.insert("case-target", "A report needs the player it is about".to_string());
            }
            if let Err(text) = validation::validate_case_subject(&subject) {
                found.insert("case-subject", text);
            }
            if let Err(text) = validation::validate_case_message(&message) {
                found.insert("case-message", text);
            }
            if !found.is_empty() {
                let first = ["case-kind", "case-subject", "case-message"]
                    .into_iter()
                    .find(|id| found.contains_key(id) || (*id == "case-kind" && found.contains_key("case-target")));
                errors.set(found);
                focus.set((focus.0.wrapping_add(1), first));
                return;
            }
            let case = NewCase {
                kind: *kind,
                subject: (*subject).clone(),
                message: (*message).clone(),
                // Only a report is about another player.
                target: (*kind == CaseKind::Report).then(|| (*target).clone().map(|(id, _)| id)).flatten(),
                game: (*game).clone(),
            };
            sending.set(true);
            failure.set(None);
            let (failure, sending, navigator) = (failure.clone(), sending.clone(), navigator.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match support_service::create_case(&case).await {
                    Ok(receipt) => {
                        if let Some(navigator) = navigator {
                            navigator.push(&AppRoute::SupportCase { id: receipt.id });
                        }
                    }
                    Err(error) => {
                        failure.set(Some(if support_service::is_daily_limit(&error) {
                            format!(
                                "You have opened 10 cases in the last 24 hours, which is the limit. Add to one of your open cases instead, or try again {}.",
                                api::retry_after_seconds(&error).map(support_service::wait_text).unwrap_or_else(|| "tomorrow".to_string())
                            )
                        } else {
                            match describe(&error).as_str() {
                                "Player not found" => "That player no longer exists, so the report cannot be sent.".to_string(),
                                "A different player is required" => "A report must be about another player.".to_string(),
                                "Invalid case" => "The server did not accept this case. Check the subject and message.".to_string(),
                                other => other.to_string(),
                            }
                        }));
                        sending.set(false);
                    }
                }
            });
        })
    };

    let is_report = *kind == CaseKind::Report;
    let kind_help = match *kind {
        CaseKind::Support => "A question or a problem with the game, your chips or your account.",
        CaseKind::Report => "Tell staff about another player's behaviour. The player is not told who reported them.",
        CaseKind::Appeal => "Ask staff to look again at a decision about your account, such as a chat mute.",
    };
    let target_name = |name: &Option<String>| name.clone().unwrap_or_else(|| "A player whose name could not be looked up".to_string());

    html! {
        <div class="sp-page sp-new">
            <Link<AppRoute> to={AppRoute::Support} classes="sp-back">{"← My cases"}</Link<AppRoute>>
            <h1>{"New case"}</h1>
            <form class="sp-form" onsubmit={on_submit} novalidate=true>
                <div class="form-group">
                    <label for="case-kind" class="form-label">{"What is this about?"}</label>
                    <select id="case-kind" class="form-input" onchange={on_kind} disabled={*sending} aria-describedby="case-kind-hint">
                        { for CaseKind::ALL.into_iter().map(|option| html! {
                            <option value={option.wire()} selected={option == *kind}>{option.label()}</option>
                        }) }
                    </select>
                    <p class="field-hint" id="case-kind-hint">{kind_help}</p>
                </div>

                if is_report {
                    <div class="sp-attached" data-testid="case-target">
                        <span class="sp-attached-label">{"Player reported"}</span>
                        { match &*target {
                            Some((_, name)) => html! {
                                <>
                                    <span class="sp-attached-value">{target_name(name)}</span>
                                    <button type="button" class="btn-link" onclick={on_drop_target} disabled={*sending}>{"Remove"}</button>
                                </>
                            },
                            None if !from_hand.is_empty() => html! {
                                <select id="case-target-pick" class="form-input" onchange={on_pick} disabled={*sending} aria-label="Player reported">
                                    <option value="" selected=true>{"Choose a player from the hand"}</option>
                                    { for from_hand.iter().map(|(id, name)| html! { <option value={id.clone()}>{name}</option> }) }
                                </select>
                            },
                            None => html! {
                                <span class="sp-sub">{"No player chosen. Open the player's profile in the lobby or at a table and use Report there, or report from one of your hands."}</span>
                            },
                        } }
                        if let Some(error) = errors.get("case-target") {
                            <p class="error-text" id="case-target-error" role="alert">{error}</p>
                        }
                    </div>
                }
                if game.is_some() {
                    <div class="sp-attached" data-testid="case-game">
                        <span class="sp-attached-label">{"Hand attached"}</span>
                        <span class="sp-attached-value">
                            { match &*hand {
                                None => "Looking up the hand…".to_string(),
                                Some(Some(hand)) => hand_summary(hand),
                                Some(None) => "A hand whose details cannot be shown here".to_string(),
                            } }
                        </span>
                        <button type="button" class="btn-link" onclick={on_drop_game} disabled={*sending}>{"Remove"}</button>
                    </div>
                }

                <FormField
                    id="case-subject"
                    label="Subject"
                    autocomplete="off"
                    hint={format!("{} to {} characters.", validation::CASE_SUBJECT_MIN, validation::CASE_SUBJECT_MAX)}
                    maxlength={validation::CASE_SUBJECT_MAX}
                    value={(*subject).clone()}
                    on_input={on_subject}
                    error={errors.get("case-subject").cloned()}
                    disabled={*sending}
                    required=true
                />
                <TextArea
                    id="case-message"
                    label="Message"
                    value={(*message).clone()}
                    on_input={on_message}
                    max={validation::CASE_MESSAGE_MAX}
                    rows={7}
                    error={errors.get("case-message").cloned()}
                    disabled={*sending}
                    hint={"Do not include passwords or codes.".to_string()}
                />
                if let Some(failure) = &*failure {
                    <p class="error-banner" id="case-failure" role="alert">{failure}</p>
                }
                <div class="sp-actions">
                    <button type="submit" class="btn btn-primary" id="case-submit" disabled={*sending}>
                        { if *sending { "Sending…" } else { "Send to support" } }
                    </button>
                    <Link<AppRoute> to={AppRoute::Support} classes="btn btn-secondary">{"Cancel"}</Link<AppRoute>>
                </div>
                <p class="sp-sub">{"You can open up to 10 cases in 24 hours."}</p>
            </form>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "7df73136-efef-4dfe-b8bf-0a505b6b0258";
    const G: &str = "6db7daa2-269b-402e-a62c-c8b57f2a1bdf";

    #[test]
    fn reads_a_report_link() {
        let prefill = parse_prefill(&format!("?kind=report&player={P}&name=pt_r3_b9v68j&game={G}"));
        assert_eq!(prefill.kind, Some(CaseKind::Report));
        assert_eq!(prefill.player.as_deref(), Some(P));
        assert_eq!(prefill.name.as_deref(), Some("pt_r3_b9v68j"));
        assert_eq!(prefill.game.as_deref(), Some(G));
    }

    #[test]
    fn drops_what_cannot_be_trusted() {
        let prefill = parse_prefill("kind=investigation&player=not-a-uuid&name=mallory&game=123");
        assert_eq!(prefill, Prefill::default());
        // Names are cut to a sensible length and keep no control characters.
        let long = format!("?player={P}&name={}", "x".repeat(80));
        assert_eq!(parse_prefill(&long).name.map(|name| name.len()), Some(40));
        assert_eq!(parse_prefill("").kind, None);
        assert_eq!(parse_prefill("?kind=appeal").kind, Some(CaseKind::Appeal));
    }
}
