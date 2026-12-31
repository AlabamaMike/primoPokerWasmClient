//! "Verify this deal" on the hand player (Phase 8B), and the request for a
//! staff review of a hand.
//!
//! The check runs in this browser only, with the backend's reference
//! verifier (`verify-hand.mjs`, shipped byte for byte as `verify-hand.js` so that every host serves it as a script, and bundled with the
//! page: it uses no network). The replay is fetched from our own server
//! for the signed-in player and handed to that module; it is never sent
//! anywhere else, never stored and never logged. A review request carries
//! the hand's id, the player's words and, if they leave the box ticked,
//! the saved receipt (a hash). It never carries cards.

use serde_json::{json, Value};
use wasm_bindgen::prelude::*;
use web_sys::{HtmlInputElement, HtmlTextAreaElement};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::game::receipts::{self, Receipt};
use crate::services::api::{self, Auth};
use crate::types::{AppRoute, PokerError};

#[wasm_bindgen(module = "/src/components/game/replay/verify-hand.js")]
extern "C" {
    /// The reference verifier: `(replay, saved commitment) -> {status, …}`.
    #[wasm_bindgen(js_name = verifyHand, catch)]
    async fn verify_hand(replay: JsValue, expected: JsValue) -> Result<JsValue, JsValue>;
}

/// Why a hand cannot be checked.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Unavailable {
    /// This browser holds no receipt for the hand under this account.
    NoReceipt,
    /// The record has no deal proof (`fairness: null`): an older hand.
    NoProof,
    /// The record's action list is cut short.
    Truncated,
    /// The record does not list the blinds.
    NoBlinds,
    /// The record could not be fetched; the sentence says why.
    Record(String),
    /// The verifier could not run in this browser.
    Verifier,
}

impl Unavailable {
    pub fn text(&self) -> String {
        match self {
            Unavailable::NoReceipt => "This browser has no receipt for this hand under your account. A receipt is saved when you see the hand start at the table on this device; one copied afterwards from the hand's record would prove nothing, so none is used.".to_string(),
            Unavailable::NoProof => "This hand's record has no deal proof. Hands played before deal verification was introduced cannot be checked.".to_string(),
            Unavailable::Truncated => "The record of this hand is cut short (its list of actions is incomplete), so the chips cannot be followed from the blinds to the payout.".to_string(),
            Unavailable::NoBlinds => "The record of this hand does not list the blinds that were posted, so the chips cannot be followed from the start.".to_string(),
            Unavailable::Record(why) => format!("The hand's record could not be read: {}", why),
            Unavailable::Verifier => "The check could not run in this browser (it needs a secure page and a current browser). Nothing was sent anywhere.".to_string(),
        }
    }
}

/// What the check found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outcome {
    Verified { visible_cards: u64, pot: i64 },
    Unavailable(Unavailable),
    Mismatch,
}

/// What can be said before the verifier runs: the reasons the reference
/// verifier itself answers "unavailable" for, told apart.
pub(crate) fn precheck(replay: &Value, receipt: Option<&str>) -> Option<Unavailable> {
    if replay.get("fairness").is_none_or(Value::is_null) {
        return Some(Unavailable::NoProof);
    }
    if receipt.is_none() {
        return Some(Unavailable::NoReceipt);
    }
    if replay.get("truncated").and_then(Value::as_bool).unwrap_or(false) {
        return Some(Unavailable::Truncated);
    }
    if replay.get("blindPosts").is_none_or(Value::is_null) {
        return Some(Unavailable::NoBlinds);
    }
    None
}

/// Read the verifier's answer.
pub(crate) fn read_answer(answer: &Value) -> Outcome {
    match answer.get("status").and_then(Value::as_str) {
        Some("verified") => Outcome::Verified {
            visible_cards: answer.get("visibleCards").and_then(Value::as_u64).unwrap_or(0),
            pot: answer.get("pot").and_then(Value::as_i64).unwrap_or(0),
        },
        Some("mismatch") => Outcome::Mismatch,
        // "unavailable", or anything this page does not know: not a pass.
        _ => Outcome::Unavailable(Unavailable::Verifier),
    }
}

/// A mismatch is believed only after the record has been fetched again.
#[cfg(test)]
pub(crate) fn settle(first: Outcome, second: impl FnOnce() -> Outcome) -> Outcome {
    match first {
        Outcome::Mismatch => second(),
        other => other,
    }
}

pub(crate) const VERIFIED_TITLE: &str = "Visible cards and payout match";
pub(crate) const UNAVAILABLE_TITLE: &str = "Verification unavailable";
pub(crate) const MISMATCH_TITLE: &str = "This record does not match your receipt";
pub(crate) const CANNOT_PROVE: &str = "What this check cannot show: that the shuffle was random, what the cards that stayed hidden were, that every player was sent the same thing, or that the recorded actions are the ones that were played. If you doubt an action, compare it with what you saw at the table.";
pub(crate) const MISMATCH_TEXT: &str = "Your receipt is kept as it was. The record was fetched a second time and still does not fit it, or its cards and chips do not add up. That alone does not establish that anything improper happened; you can ask the staff to review the hand.";

pub(crate) fn verified_text(visible_cards: u64, pot: i64) -> String {
    format!(
        "Checked on this device against the receipt this browser saved when the hand began: the {} cards you were allowed to see are the ones sealed before the first action, no card appears twice, and the chips paid in, the pots, the hand ranks and the awards add up for a pot of {} chips.",
        visible_cards,
        crate::components::game::money(pot)
    )
}

/// The message of a review request, as the server counts it.
pub(crate) const MESSAGE_MIN: usize = 3;
pub(crate) const MESSAGE_MAX: usize = 1_200;

pub(crate) fn message_problem(message: &str) -> Option<String> {
    let length = message.trim().chars().count();
    if length < MESSAGE_MIN {
        Some(format!("Say what should be reviewed, in at least {} characters.", MESSAGE_MIN))
    } else if length > MESSAGE_MAX {
        Some(format!("That is {} characters; the limit is {}.", length, MESSAGE_MAX))
    } else {
        None
    }
}

/// The request body. The commitment is sent only when the player left it in.
pub(crate) fn dispute_body(game_id: &str, message: &str, commitment: Option<&str>) -> Value {
    let mut body = json!({ "gameId": game_id, "message": message.trim() });
    if let Some(commitment) = commitment.filter(|value| receipts::is_commitment(value)) {
        body["commitment"] = json!(commitment);
    }
    body
}

/// How a refused review request is told to the player.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DisputeError {
    /// 400 `INVALID_DISPUTE`; the field the server named.
    Invalid { field: Option<String> },
    /// 404 `HAND_NOT_FOUND`: missing, expired, or not a hand of ours.
    HandNotFound,
    /// 429: a short cooldown (seconds) or the daily allowance.
    Limited { retry_after: Option<u64>, daily: bool },
    Other(String),
}

pub(crate) fn dispute_error(status: Option<u16>, code: Option<&str>, field: Option<String>, retry_after: Option<u64>, message: &str) -> DisputeError {
    match (status, code) {
        (_, Some("INVALID_DISPUTE")) => DisputeError::Invalid { field },
        (_, Some("HAND_NOT_FOUND")) | (Some(404), _) => DisputeError::HandNotFound,
        (Some(429), code) => DisputeError::Limited {
            retry_after,
            daily: code == Some("DAILY_CASE_LIMIT") || message.to_ascii_lowercase().contains("daily"),
        },
        _ => DisputeError::Other(message.to_string()),
    }
}

impl DisputeError {
    pub fn text(&self) -> String {
        match self {
            DisputeError::Invalid { field } => match field.as_deref() {
                Some("message") => format!("The server did not accept the message. It must be {} to {} characters.", MESSAGE_MIN, MESSAGE_MAX),
                Some("commitment") => "The server did not accept the saved receipt. Untick \"Include my saved receipt\" and send again.".to_string(),
                Some("gameId") => "The server did not recognise this hand's ID.".to_string(),
                _ => "The server did not accept the request. Check the message and send again.".to_string(),
            },
            DisputeError::HandNotFound => "The server has no record of this hand for your account. Hands are kept for 90 days, and only a player who was in the hand can ask for its review. You can still write to support.".to_string(),
            DisputeError::Limited { daily: true, .. } => "You have reached today's limit for new support cases. Nothing was sent. You can add to a case you already have open.".to_string(),
            DisputeError::Limited { retry_after, .. } => match retry_after {
                Some(seconds) => format!("Too many requests just now. Nothing was sent; try again in {} seconds.", seconds),
                None => "Too many requests just now. Nothing was sent; try again in a minute.".to_string(),
            },
            DisputeError::Other(message) => format!("The request was not sent: {}", message),
        }
    }

    /// The ordinary support form is the way on.
    pub fn use_support(&self) -> bool {
        matches!(self, DisputeError::HandNotFound)
    }
}

fn error_of(error: &PokerError) -> DisputeError {
    let message = match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message) => message.clone(),
        other => other.to_string(),
    };
    dispute_error(api::error_status(error), api::error_code(error).as_deref(), api::error_field(error), api::retry_after_seconds(error), &message)
}

async fn fetch_record(game_id: &str) -> Result<Value, Unavailable> {
    api::get::<Value>(&format!("/api/games/{}/replay", game_id), Auth::Bearer)
        .await
        .map_err(|error| Unavailable::Record(error_of(&error).text_for_record()))
}

impl DisputeError {
    fn text_for_record(&self) -> String {
        match self {
            DisputeError::HandNotFound => "the server has no record of this hand for your account (hands are kept for 90 days).".to_string(),
            DisputeError::Limited { retry_after: Some(seconds), .. } => format!("too many requests just now; try again in {} seconds.", seconds),
            DisputeError::Limited { .. } => "too many requests just now; try again in a minute.".to_string(),
            DisputeError::Other(message) => message.clone(),
            DisputeError::Invalid { .. } => "the server did not accept the request.".to_string(),
        }
    }
}

/// One run of the verifier over one fetched record.
async fn run(record: &Value, commitment: &str) -> Outcome {
    let Ok(replay) = js_sys::JSON::parse(&record.to_string()) else { return Outcome::Unavailable(Unavailable::Verifier) };
    let Ok(answer) = verify_hand(replay, JsValue::from_str(commitment)).await else {
        return Outcome::Unavailable(Unavailable::Verifier);
    };
    let text = js_sys::JSON::stringify(&answer).ok().and_then(|text| text.as_string()).unwrap_or_default();
    read_answer(&serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Fetch, check, and on a mismatch fetch and check once more.
async fn check(game_id: String, receipt: Option<Receipt>) -> Outcome {
    let commitment = receipt.as_ref().map(|receipt| receipt.commitment.clone());
    let record = match fetch_record(&game_id).await {
        Ok(record) => record,
        Err(why) => return Outcome::Unavailable(why),
    };
    if record.get("gameId").and_then(Value::as_str) != Some(game_id.as_str()) {
        return Outcome::Unavailable(Unavailable::Record("the server answered with another hand's record.".to_string()));
    }
    if let Some(why) = precheck(&record, commitment.as_deref()) {
        return Outcome::Unavailable(why);
    }
    let commitment = commitment.unwrap_or_default();
    match run(&record, &commitment).await {
        Outcome::Mismatch => match fetch_record(&game_id).await {
            Ok(again) => run(&again, &commitment).await,
            // The second copy could not be had: the first finding stands.
            Err(_) => Outcome::Mismatch,
        },
        other => other,
    }
}

#[derive(Properties, PartialEq)]
pub struct VerifyDealProps {
    pub game_id: String,
}

enum State {
    Idle,
    Running,
    Done(Outcome),
}

enum Sending {
    No,
    Yes,
    Sent(String),
    Failed(DisputeError),
}

pub enum VerifyMsg {
    Run,
    Done(Outcome),
    OpenForm(bool),
    Message(String),
    Include(bool),
    Send,
    Sent(Result<String, DisputeError>),
}

pub struct VerifyDeal {
    state: State,
    receipt: Option<Receipt>,
    form_open: bool,
    message: String,
    include: bool,
    sending: Sending,
}

impl Component for VerifyDeal {
    type Message = VerifyMsg;
    type Properties = VerifyDealProps;

    fn create(ctx: &Context<Self>) -> Self {
        let receipt = receipts::saved(&ctx.props().game_id);
        Self { state: State::Idle, include: receipt.is_some(), receipt, form_open: false, message: String::new(), sending: Sending::No }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            VerifyMsg::Run => {
                if matches!(self.state, State::Running) {
                    return false;
                }
                // The hand may have been played in another tab since.
                self.receipt = receipts::saved(&ctx.props().game_id);
                self.state = State::Running;
                let game_id = ctx.props().game_id.clone();
                let receipt = self.receipt.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    link.send_message(VerifyMsg::Done(check(game_id, receipt).await));
                });
            }
            VerifyMsg::Done(outcome) => {
                if outcome == Outcome::Mismatch {
                    self.form_open = true;
                    self.include = self.receipt.is_some();
                }
                self.state = State::Done(outcome);
            }
            VerifyMsg::OpenForm(open) => self.form_open = open,
            VerifyMsg::Message(message) => self.message = message,
            VerifyMsg::Include(include) => self.include = include,
            VerifyMsg::Send => {
                if matches!(self.sending, Sending::Yes | Sending::Sent(_)) || message_problem(&self.message).is_some() {
                    return false;
                }
                self.sending = Sending::Yes;
                let commitment = self.receipt.as_ref().filter(|_| self.include).map(|receipt| receipt.commitment.clone());
                let body = dispute_body(&ctx.props().game_id, &self.message, commitment.as_deref());
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // Sent once, on the player's click; never repeated here.
                    let result = api::post::<Value, Value>("/api/cases/hand-dispute", &body, Auth::Bearer).await;
                    link.send_message(VerifyMsg::Sent(match result {
                        Ok(data) => match data.get("id").and_then(Value::as_str) {
                            Some(id) => Ok(id.to_string()),
                            None => Err(DisputeError::Other("the server's answer could not be read. Look under Support before sending again.".to_string())),
                        },
                        Err(error) => Err(error_of(&error)),
                    }));
                });
            }
            VerifyMsg::Sent(result) => {
                self.sending = match result {
                    Ok(id) => Sending::Sent(id),
                    Err(error) => Sending::Failed(error),
                };
            }
        }
        true
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let running = matches!(self.state, State::Running);
        html! {
            <section class="pp-panel pp-verify" aria-labelledby="pp-verify-title" data-testid="verify-deal">
                <h2 id="pp-verify-title" class="pp-panel-title">{"Deal verification"}</h2>
                { match &self.state {
                    State::Idle | State::Running => html! {
                        <p class="pp-note">
                            { if self.receipt.is_some() {
                                "This browser saved a receipt of the deal when the hand began. The check compares this record with it, here on your device."
                            } else {
                                "Checks this record against the receipt this browser saved when the hand began, here on your device."
                            } }
                        </p>
                    },
                    State::Done(Outcome::Verified { visible_cards, pot }) => html! {
                        <div class="pp-verify-result ok" role="status" data-verify="verified">
                            <strong><span aria-hidden="true">{"✓ "}</span>{VERIFIED_TITLE}</strong>
                            <p>{verified_text(*visible_cards, *pot)}</p>
                            <p class="pp-note">{CANNOT_PROVE}</p>
                        </div>
                    },
                    State::Done(Outcome::Unavailable(why)) => html! {
                        <div class="pp-verify-result" role="status" data-verify="unavailable">
                            <strong>{UNAVAILABLE_TITLE}</strong>
                            <p>{why.text()}</p>
                            <p class="pp-note">{"Nothing was found wrong; the hand simply cannot be checked from here."}</p>
                        </div>
                    },
                    State::Done(Outcome::Mismatch) => html! {
                        <div class="pp-verify-result warn" role="alert" data-verify="mismatch">
                            <strong><span aria-hidden="true">{"! "}</span>{MISMATCH_TITLE}</strong>
                            <p>{MISMATCH_TEXT}</p>
                            <p class="pp-note">{CANNOT_PROVE}</p>
                        </div>
                    },
                } }
                if self.receipt.as_ref().is_some_and(|receipt| receipt.differing.is_some()) {
                    <p class="pp-note warn" data-verify-note="changed">{"While this hand was played, the table later sent a receipt different from the first one. The first is the one used here."}</p>
                }
                <div class="pp-row">
                    <button type="button" class="pp-btn" disabled={running} onclick={link.callback(|_| VerifyMsg::Run)} data-testid="verify-run">
                        { match self.state { State::Running => "Checking...", State::Done(_) => "Check again", State::Idle => "Verify this deal" } }
                    </button>
                    if !self.form_open && !matches!(self.sending, Sending::Sent(_)) {
                        <button type="button" class="pp-btn subtle" onclick={link.callback(|_| VerifyMsg::OpenForm(true))} data-testid="dispute-open">{"Ask for a review"}</button>
                    }
                </div>
                { self.view_form(ctx) }
            </section>
        }
    }
}

impl VerifyDeal {
    fn view_form(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        if let Sending::Sent(id) = &self.sending {
            return html! {
                <div class="pp-verify-result ok" role="status" data-dispute="sent">
                    <strong>{"Review requested"}</strong>
                    <p>{"The support team has your request. Their answer, and anything you want to add, is in the case."}</p>
                    <Link<AppRoute> to={AppRoute::SupportCase { id: id.clone() }} classes="pp-btn subtle">{"Open the case"}</Link<AppRoute>>
                </div>
            };
        }
        if !self.form_open {
            return html! {};
        }
        let problem = message_problem(&self.message);
        let length = self.message.trim().chars().count();
        let sending = matches!(self.sending, Sending::Yes);
        let on_submit = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            VerifyMsg::Send
        });
        html! {
            <form class="pp-dispute" onsubmit={on_submit} data-testid="dispute-form">
                <label for="pp-dispute-message">{"What should the staff review in this hand?"}</label>
                <textarea id="pp-dispute-message" rows="4" maxlength={(MESSAGE_MAX + 200).to_string()} value={self.message.clone()} disabled={sending}
                    aria-describedby="pp-dispute-count"
                    oninput={link.callback(|event: InputEvent| VerifyMsg::Message(event.target_unchecked_into::<HtmlTextAreaElement>().value()))} />
                <p id="pp-dispute-count" class={classes!("pp-note", (length > MESSAGE_MAX).then_some("warn"))}>{format!("{} of {} characters", length, MESSAGE_MAX)}</p>
                if self.receipt.is_some() {
                    <label class="pp-dispute-include">
                        <input type="checkbox" checked={self.include} disabled={sending}
                            onchange={link.callback(|event: Event| VerifyMsg::Include(event.target_unchecked_into::<HtmlInputElement>().checked()))} />
                        <span>{"Include my saved receipt (a hash of the deal; it contains no cards)"}</span>
                    </label>
                }
                <p class="pp-note">{"Only this hand's ID, your message and, if ticked, the receipt are sent. Your cards and this record are not attached; the staff read the hand from the server's own copy."}</p>
                if let Sending::Failed(error) = &self.sending {
                    <div class="pp-action-error" role="alert" data-dispute="error">
                        {error.text()}
                        if error.use_support() {
                            {" "}<Link<AppRoute> to={AppRoute::SupportNew}>{"Write to support"}</Link<AppRoute>>
                        }
                    </div>
                }
                <div class="pp-row">
                    <button type="submit" class="pp-btn" disabled={sending || problem.is_some()}>{ if sending { "Sending..." } else { "Send to support" } }</button>
                    <button type="button" class="pp-btn subtle" disabled={sending} onclick={link.callback(|_| VerifyMsg::OpenForm(false))}>{"Cancel"}</button>
                </div>
            </form>
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIPT: &str = "6ad15f441d659d2c4e39b7d95887d5a887d83a9be1cc9b1bcb86853768d3b0b3";

    fn record() -> Value {
        json!({"gameId":"g","truncated":false,"blindPosts":[{"playerId":"a","type":"small_blind","amount":5}],
            "fairness":{"protocol":"primo.deal.v1","commitment":RECEIPT,"digests":[],"openings":[]}})
    }

    #[test]
    fn the_reasons_a_hand_cannot_be_checked_are_told_apart() {
        assert_eq!(precheck(&record(), Some(RECEIPT)), None);
        assert_eq!(precheck(&record(), None), Some(Unavailable::NoReceipt));
        let mut older = record();
        older["fairness"] = Value::Null;
        // An older hand is said as such even without a receipt.
        assert_eq!(precheck(&older, None), Some(Unavailable::NoProof));
        assert_eq!(precheck(&older, Some(RECEIPT)), Some(Unavailable::NoProof));
        let mut cut = record();
        cut["truncated"] = json!(true);
        assert_eq!(precheck(&cut, Some(RECEIPT)), Some(Unavailable::Truncated));
        let mut blind = record();
        blind.as_object_mut().unwrap().remove("blindPosts");
        assert_eq!(precheck(&blind, Some(RECEIPT)), Some(Unavailable::NoBlinds));
        // Never a receipt taken from the record itself.
        assert!(Unavailable::NoReceipt.text().contains("none is used"));
    }

    #[test]
    fn the_verifiers_answer_is_read_and_nothing_unknown_passes() {
        // As answered for a real staging replay.
        assert_eq!(read_answer(&json!({"status":"verified","visibleCards":9,"pot":20})), Outcome::Verified { visible_cards: 9, pot: 20 });
        assert_eq!(read_answer(&json!({"status":"mismatch"})), Outcome::Mismatch);
        assert_eq!(read_answer(&json!({"status":"unavailable"})), Outcome::Unavailable(Unavailable::Verifier));
        assert_eq!(read_answer(&json!({"status":"ok"})), Outcome::Unavailable(Unavailable::Verifier));
        assert_eq!(read_answer(&Value::Null), Outcome::Unavailable(Unavailable::Verifier));
    }

    #[test]
    fn a_mismatch_stands_only_after_a_second_look() {
        assert_eq!(settle(Outcome::Mismatch, || Outcome::Verified { visible_cards: 9, pot: 20 }), Outcome::Verified { visible_cards: 9, pot: 20 });
        assert_eq!(settle(Outcome::Mismatch, || Outcome::Mismatch), Outcome::Mismatch);
        let verified = Outcome::Verified { visible_cards: 4, pot: 3 };
        assert_eq!(settle(verified.clone(), || panic!("no second look after a pass")), verified);
    }

    #[test]
    fn the_wording_does_not_overclaim() {
        let text = verified_text(9, 1_500);
        assert!(text.contains("9 cards") && text.contains("1500 chips") && !text.contains('$'));
        for word in ["fair", "proves", "proof", "guarantee"] {
            assert!(!text.to_lowercase().contains(word) && !VERIFIED_TITLE.to_lowercase().contains(word), "{}", word);
        }
        assert!(CANNOT_PROVE.contains("random") && CANNOT_PROVE.contains("hidden") && CANNOT_PROVE.contains("every player") && CANNOT_PROVE.contains("actions"));
        assert!(MISMATCH_TEXT.contains("does not establish"));
        assert_eq!(VERIFIED_TITLE, "Visible cards and payout match");
        assert_eq!(UNAVAILABLE_TITLE, "Verification unavailable");
    }

    #[test]
    fn a_review_request_carries_the_id_the_words_and_at_most_the_receipt() {
        assert_eq!(dispute_body("g", "  look at the river  ", None), json!({"gameId":"g","message":"look at the river"}));
        assert_eq!(dispute_body("g", "look", Some(RECEIPT)), json!({"gameId":"g","message":"look","commitment":RECEIPT}));
        // Something that is not a receipt is never sent as one.
        assert_eq!(dispute_body("g", "look", Some("zz")), json!({"gameId":"g","message":"look"}));
        assert!(message_problem("ab").is_some() && message_problem("  ab  ").is_some());
        assert!(message_problem("abc").is_none() && message_problem(&"x".repeat(1_200)).is_none());
        assert!(message_problem(&"x".repeat(1_201)).is_some());
    }

    #[test]
    fn refusals_of_a_review_request_have_their_own_words() {
        // As answered on staging.
        let invalid = |field: &str| dispute_error(Some(400), Some("INVALID_DISPUTE"), Some(field.to_string()), None, "Invalid hand dispute");
        assert!(invalid("message").text().contains("3 to 1200"));
        assert!(invalid("commitment").text().contains("Untick"));
        assert!(invalid("gameId").text().contains("hand's ID"));
        let gone = dispute_error(Some(404), Some("HAND_NOT_FOUND"), None, None, "Hand not found");
        assert!(gone == DisputeError::HandNotFound && gone.use_support() && gone.text().contains("90 days"));
        let cooldown = dispute_error(Some(429), Some("RATE_LIMIT_EXCEEDED"), None, Some(12), "Too many requests");
        assert!(cooldown.text().contains("12 seconds") && !cooldown.use_support());
        let daily = dispute_error(Some(429), Some("DAILY_CASE_LIMIT"), None, None, "Daily case limit reached");
        assert!(daily.text().contains("today's limit") && daily.text().contains("Nothing was sent"));
        assert!(dispute_error(Some(503), Some("MAINTENANCE"), None, None, "Maintenance").text().contains("Maintenance"));
    }
}
