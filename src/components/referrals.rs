// /invite: "Invite friends". The player's referral totals, their personal
// code and share links, the current offers, and their own welcome reward
// (enrollment, progress, claim and receipt). Chips here are play chips.
// Nothing is claimed, accepted or sent by itself: every request on this
// page follows a click, and a claim is one empty request per click.
use gloo_events::EventListener;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;
use yew_router::prelude::Link;

use crate::services::referral_service::{self as referral, Award, Campaign, Dashboard, Enrollment, Refusal};
use crate::services::{api, auth_service};
use crate::types::AppRoute;
use crate::utils::format;

#[derive(Clone, PartialEq)]
enum View {
    Loading,
    Ready(Box<Dashboard>),
    Failed(Refusal),
}

#[derive(Clone, PartialEq)]
enum Step {
    Idle,
    Working,
    Refused(Refusal),
}

fn utc_minute(millis: f64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis as i64)
        .map(|moment| moment.format("%-d %b %Y, %H:%M UTC").to_string())
        .unwrap_or_default()
}

fn chips(amount: u64) -> String {
    let text = format::money(amount.min(i64::MAX as u64) as i64);
    if amount == 1 {
        format!("{} play chip", text)
    } else {
        format!("{} play chips", text)
    }
}

/// `navigator.clipboard.writeText`; false when the browser has none.
fn copy(text: &str) -> bool {
    let Some(window) = web_sys::window() else { return false };
    let get = |target: &JsValue, key: &str| js_sys::Reflect::get(target, &JsValue::from_str(key)).ok();
    let Some(clipboard) = get(&window, "navigator").and_then(|navigator| get(&navigator, "clipboard")).filter(|clipboard| clipboard.is_object()) else {
        return false;
    };
    let Some(write) = get(&clipboard, "writeText").and_then(|write| write.dyn_into::<js_sys::Function>().ok()) else {
        return false;
    };
    write.call1(&clipboard, &JsValue::from_str(text)).is_ok()
}

/// What an offer's link is, in words.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LinkKind {
    /// Campaign and the player's referral code.
    Referral,
    /// The player used up this offer's rewarded referrals.
    Direct,
    /// The player has no personal code yet.
    OfferOnly,
}

pub fn link_kind(campaign: &Campaign, has_code: bool) -> LinkKind {
    if campaign.referral_limit_reached {
        LinkKind::Direct
    } else if has_code && campaign.link.as_deref().is_some_and(|link| link.contains(referral::REFERRAL_FIELD)) {
        LinkKind::Referral
    } else {
        LinkKind::OfferOnly
    }
}

/// The requirement as a sentence, with the server's numbers.
pub fn conditions_text(conditions: &referral::Conditions) -> String {
    format!(
        "{} qualifying {} against at least {} different {}, among your latest {} hands since you signed up.",
        conditions.hands,
        if conditions.hands == 1 { "hand" } else { "hands" },
        conditions.opponents,
        if conditions.opponents == 1 { "opponent" } else { "opponents" },
        conditions.window
    )
}

#[derive(Properties, PartialEq)]
struct ShareProps {
    /// Element id prefix.
    id: AttrValue,
    label: AttrValue,
    /// The absolute link.
    url: AttrValue,
}

/// A link shown for review with a copy button. The link is only ever put
/// on the clipboard by the player's click; it is not navigated to here.
#[function_component(ShareLink)]
fn share_link(props: &ShareProps) -> Html {
    let copied = use_state(|| None::<bool>);
    {
        let copied = copied.clone();
        use_effect_with(props.url.clone(), move |_| copied.set(None));
    }
    let onclick = {
        let (copied, url) = (copied.clone(), props.url.clone());
        Callback::from(move |_: MouseEvent| copied.set(Some(copy(&url))))
    };
    let onfocus = Callback::from(|event: FocusEvent| {
        if let Some(input) = event.target_dyn_into::<web_sys::HtmlInputElement>() {
            input.select();
        }
    });
    html! {
        <div class="rf-share">
            <label class="rf-share-label" for={format!("{}-link", props.id)}>{props.label.clone()}</label>
            <div class="rf-share-row">
                <input class="form-input rf-share-link" id={format!("{}-link", props.id)} type="text" readonly=true value={props.url.clone()} {onfocus} />
                <button type="button" class="btn btn-secondary rf-copy" id={format!("{}-copy", props.id)} {onclick}>{"Copy link"}</button>
            </div>
            { match *copied {
                Some(true) => html! { <p class="rf-copied" id={format!("{}-copied", props.id)} role="status">{"Copied. Paste it wherever you want to share it."}</p> },
                Some(false) => html! { <p class="rf-copied" id={format!("{}-copied", props.id)} role="status">{"This browser would not copy it. Select the link above and copy it yourself."}</p> },
                None => html! {},
            } }
        </div>
    }
}

fn receipt(award: &Award) -> Html {
    if award.paid {
        html! {
            <div class="rf-receipt paid" id="rf-receipt" data-status="paid" role="status">
                <p class="rf-receipt-head">{ format!("Welcome reward paid: {}", chips(award.amount)) }</p>
                <dl class="rf-facts">
                    <div><dt>{"Offer"}</dt><dd id="rf-receipt-offer">{award.campaign_code.clone()}</dd></div>
                    if let Some(at) = award.paid_at {
                        <div><dt>{"Paid"}</dt><dd id="rf-receipt-time">{utc_minute(at)}</dd></div>
                    }
                    if let Some(id) = &award.transaction_id {
                        <div><dt>{"Wallet transaction"}</dt><dd id="rf-receipt-tx" class="rf-mono">{id.clone()}</dd></div>
                    }
                </dl>
                <p class="pg-note">
                    {"The chips are in your bankroll and listed in your wallet history as an adjustment. They do not count against your daily deposit allowance. "}
                    <Link<AppRoute> to={AppRoute::Profile}>{"Open your wallet"}</Link<AppRoute>>
                </p>
            </div>
        }
    } else {
        html! {
            <div class="rf-receipt pending" id="rf-receipt" data-status="pending" role="status">
                <p class="rf-receipt-head">{ format!("Welcome reward reserved: {}", chips(award.amount)) }</p>
                <p class="pg-note">
                    { format!("Your place in offer {} is held, but the payment has not gone through yet. It cannot be paid twice. You can try the claim again below; the server also finishes reserved rewards by itself within about ten minutes.", award.campaign_code) }
                </p>
            </div>
        }
    }
}

#[function_component(InvitePage)]
pub fn invite_page() -> Html {
    let view = use_state(|| View::Loading);
    let reading = use_state(|| false);
    let code_step = use_state(|| Step::Idle);
    let claim_step = use_state(|| Step::Idle);
    // The receipt of a claim made on this page, until the dashboard shows it.
    let claimed = use_state(|| None::<Award>);
    let account = use_state(|| auth_service::stored_user().map(|user| user.id.to_string()));

    let load = {
        let (view, reading) = (view.clone(), reading.clone());
        Callback::from(move |_: ()| {
            if *reading {
                return;
            }
            reading.set(true);
            let (view, reading) = (view.clone(), reading.clone());
            spawn_local(async move {
                match referral::dashboard().await {
                    Ok(board) => view.set(View::Ready(Box::new(board))),
                    // A failed re-read keeps what is on screen out of the way
                    // only when there was nothing to show.
                    Err(refusal) => view.set(View::Failed(refusal)),
                }
                reading.set(false);
            });
        })
    };

    // Read on arrival, and again from scratch when the account changes.
    {
        let (load, view, claimed, code_step, claim_step) = (load.clone(), view.clone(), claimed.clone(), code_step.clone(), claim_step.clone());
        use_effect_with((*account).clone(), move |_| {
            view.set(View::Loading);
            claimed.set(None);
            code_step.set(Step::Idle);
            claim_step.set(Step::Idle);
            load.emit(());
        });
    }
    {
        let account = account.clone();
        use_effect_with((), move |_| {
            let listener = web_sys::window().map(|window| {
                EventListener::new(&window, api::SESSION_EVENT, move |_| {
                    let now = auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string());
                    if *account != now {
                        account.set(now);
                    }
                })
            });
            move || drop(listener)
        });
    }

    let get_code = {
        let (code_step, load) = (code_step.clone(), load.clone());
        Callback::from(move |_: MouseEvent| {
            if *code_step == Step::Working {
                return;
            }
            code_step.set(Step::Working);
            let (code_step, load) = (code_step.clone(), load.clone());
            spawn_local(async move {
                match referral::issue_code().await {
                    Ok(_) => {
                        code_step.set(Step::Idle);
                        // The links that include the code come with the dashboard.
                        load.emit(());
                    }
                    Err(refusal) => code_step.set(Step::Refused(refusal)),
                }
            });
        })
    };

    let claim = {
        let (claim_step, claimed, load) = (claim_step.clone(), claimed.clone(), load.clone());
        Callback::from(move |_: MouseEvent| {
            if *claim_step == Step::Working {
                return;
            }
            claim_step.set(Step::Working);
            let (claim_step, claimed, load) = (claim_step.clone(), claimed.clone(), load.clone());
            spawn_local(async move {
                match referral::claim().await {
                    Ok(award) => {
                        claimed.set(Some(award));
                        claim_step.set(Step::Idle);
                    }
                    Err(refusal) => claim_step.set(Step::Refused(refusal)),
                }
                // Whatever the answer, show what the server holds now. The
                // claim itself is only ever repeated by another click.
                load.emit(());
            });
        })
    };

    let refresh = {
        let load = load.clone();
        Callback::from(move |_: MouseEvent| load.emit(()))
    };

    let header = html! {
        <header class="pg-header rf-header">
            <h1>{"Invite friends"}</h1>
            <p class="rf-intro">{"Share a link with someone new to Primo Poker. When an offer is running, a new player can earn a welcome reward of play chips, and you can earn a bonus for inviting them."}</p>
        </header>
    };

    let board = match &*view {
        View::Loading => {
            return html! {
                <main class="sp-page pg-page rf-page" id="main-content">
                    { header }
                    <p class="rf-loading" id="rf-loading" role="status">{"Reading your invitations…"}</p>
                </main>
            }
        }
        View::Failed(refusal) => {
            return html! {
                <main class="sp-page pg-page rf-page" id="main-content">
                    { header }
                    <div class="pg-card rf-card" id="rf-failed" role="alert">
                        <p>{refusal.text()}</p>
                        <button type="button" class="btn btn-secondary" id="rf-retry" onclick={refresh} disabled={*reading}>{"Try again"}</button>
                    </div>
                    // A claim that got no readable dashboard afterwards still shows its receipt.
                    if let Some(award) = &*claimed {
                        <section class="pg-card rf-card">{ receipt(award) }</section>
                    }
                </main>
            }
        }
        View::Ready(board) => board.as_ref().clone(),
    };

    let origin = referral::origin().unwrap_or_default();
    let has_code = board.referral_code.is_some();
    let personal = board.link.as_deref().and_then(|link| referral::share_url(&origin, link));
    let code_working = *code_step == Step::Working;
    let claim_working = *claim_step == Step::Working;

    let personal_card = html! {
        <section class="pg-card rf-card" id="rf-personal" aria-labelledby="rf-personal-title">
            <h2 id="rf-personal-title">{"Your personal link"}</h2>
            { match (&board.referral_code, &personal) {
                (Some(_), Some(url)) => html! {
                    <>
                        <ShareLink id="rf-personal" label="Personal link (no offer attached)" url={url.clone()} />
                        <p class="pg-note">{"This link records that you invited the player. On its own it brings no chips to either of you: for a reward, share an offer link from the list below while an offer is running."}</p>
                    </>
                },
                (Some(_), None) => html! {
                    <p class="pg-note" id="rf-personal-unreadable" role="status">{"You have a personal code, but the server sent a link this app will not show. Try again later."}</p>
                },
                (None, _) => html! {
                    <>
                        <p>{"You do not have a personal code yet. Getting one needs a verified email address; it is yours for good and asking again gives the same code."}</p>
                        <button type="button" class="btn btn-primary" id="rf-get-code" onclick={get_code} disabled={code_working} aria-busy={code_working.to_string()}>
                            { if code_working { "Getting your code…" } else { "Get my code" } }
                        </button>
                    </>
                },
            } }
            if let Step::Refused(refusal) = &*code_step {
                <p class="rf-refused" id="rf-code-refused" role="alert" data-refusal={ if *refusal == Refusal::VerificationRequired { "verify" } else { "other" } }>
                    {refusal.text()}
                    if *refusal == Refusal::VerificationRequired {
                        {" "}<Link<AppRoute> to={AppRoute::Profile}>{"Open Account security"}</Link<AppRoute>>
                    }
                </p>
            }
        </section>
    };

    let offers_card = html! {
        <section class="pg-card rf-card" id="rf-offers" aria-labelledby="rf-offers-title">
            <h2 id="rf-offers-title">{"Current offers"}</h2>
            if board.campaigns.is_empty() {
                <p id="rf-no-offers">{"No offer is running right now. Your personal link still records who you invited; it brings no chips while there is no offer."}</p>
            } else {
                <p class="pg-note" id="rf-capacity-note">{"Every offer has a limited number of rewards and an end time. Signing up with a link does not reserve one: a reward is paid only when the new player claims it in time and the offer still has room."}</p>
                <ul class="rf-offer-list">
                    { for board.campaigns.iter().map(|campaign| {
                        let kind = link_kind(campaign, has_code);
                        let url = campaign.link.as_deref().and_then(|link| referral::share_url(&origin, link));
                        let label = match kind {
                            LinkKind::Referral => "Referral link for this offer (names you as the inviter)",
                            LinkKind::Direct => "Direct offer link (does not name you)",
                            LinkKind::OfferOnly => "Offer link (does not name you)",
                        };
                        html! {
                            <li class="rf-offer" data-campaign={campaign.code.clone()} data-link-kind={format!("{:?}", kind).to_lowercase()}>
                                <h3 class="rf-offer-title">{campaign.title.clone()}<span class="rf-offer-code">{ format!(" · code {}", campaign.code) }</span></h3>
                                <dl class="rf-facts">
                                    <div><dt>{"New player's welcome reward"}</dt><dd class="rf-welcome">{chips(campaign.welcome)}</dd></div>
                                    <div><dt>{"Your bonus per rewarded referral"}</dt><dd class="rf-bonus">{ if campaign.bonus > 0 { chips(campaign.bonus) } else { "None".to_string() } }</dd></div>
                                    <div><dt>{"Ends"}</dt><dd class="rf-ends">{utc_minute(campaign.ends)}</dd></div>
                                    <div><dt>{"Rewarded referrals per inviter"}</dt><dd class="rf-cap">{ format!("Up to {}", campaign.per_sponsor) }</dd></div>
                                </dl>
                                { match kind {
                                    LinkKind::Direct => html! {
                                        <p class="pg-note rf-direct-note">{ format!("You have reached this offer's limit of {} rewarded referrals. This is a direct offer link: the new player can still earn the welcome reward, and no further bonus comes to you.", campaign.per_sponsor) }</p>
                                    },
                                    LinkKind::OfferOnly if has_code => html! {
                                        <p class="pg-note rf-offer-only-note">{"This link gives the welcome offer only and does not name you as the inviter."}</p>
                                    },
                                    LinkKind::OfferOnly => html! {
                                        <p class="pg-note rf-offer-only-note">{"Without your personal code this link gives the welcome offer only and does not name you. Get your code above and the link here becomes a referral link."}</p>
                                    },
                                    LinkKind::Referral => html! {},
                                } }
                                { match url {
                                    Some(url) => html! { <ShareLink id={format!("rf-offer-{}", campaign.code.to_lowercase())} {label} {url} /> },
                                    None => html! { <p class="pg-note rf-offer-unreadable">{"The server sent a link for this offer that this app will not show."}</p> },
                                } }
                            </li>
                        }
                    }) }
                </ul>
            }
        </section>
    };

    // The dashboard's award wins; a receipt from this page covers the
    // moment before the dashboard has been read again.
    let award = board.award.clone().or_else(|| (*claimed).clone());
    let mine_card = html! {
        <section class="pg-card rf-card" id="rf-mine" aria-labelledby="rf-mine-title">
            <h2 id="rf-mine-title">{"Your own welcome reward"}</h2>
            { match (&award, &board.enrollment) {
                (Some(award), _) => html! {
                    <>
                        { receipt(award) }
                        if !award.paid {
                            <button type="button" class="btn btn-primary" id="rf-claim-retry" onclick={claim.clone()} disabled={claim_working} aria-busy={claim_working.to_string()}>
                                { if claim_working { "Asking…" } else { "Try the claim again" } }
                            </button>
                        }
                    </>
                },
                (None, None) => html! {
                    <p id="rf-not-enrolled">{"This account was not created with a referral or offer code, so there is no welcome reward to claim. Codes can only be given while an account is created."}</p>
                },
                (None, Some(Enrollment { campaign_code: None, .. })) => html! {
                    <p id="rf-referred-only">{"You signed up with a player's referral code and no offer. That recorded who invited you; there is no reward attached to claim."}</p>
                },
                (None, Some(enrollment)) => {
                    let progress = enrollment.progress;
                    let qualified = progress.is_some_and(|progress| progress.qualified);
                    let ready = qualified && enrollment.verified;
                    let offer = enrollment.campaign_code.clone().unwrap_or_default();
                    let running = board.campaign(&offer);
                    html! {
                        <>
                            <dl class="rf-facts" id="rf-enrollment">
                                <div><dt>{"Offer"}</dt><dd id="rf-enrolled-offer">{offer.clone()}</dd></div>
                                <div><dt>{"Invited by a player"}</dt><dd id="rf-referred">{ if enrollment.referred { "Yes" } else { "No" } }</dd></div>
                                <div><dt>{"Email verified"}</dt><dd id="rf-verified" data-verified={enrollment.verified.to_string()}>{ if enrollment.verified { "Yes" } else { "Not yet" } }</dd></div>
                                if let Some(progress) = progress {
                                    <div><dt>{"Qualifying hands"}</dt><dd id="rf-progress-hands">{ format!("{} of {}", progress.hands, board.conditions.hands) }</dd></div>
                                    <div><dt>{"Different opponents"}</dt><dd id="rf-progress-opponents">{ format!("{} of {}", progress.opponents, board.conditions.opponents) }</dd></div>
                                }
                            </dl>
                            { match running {
                                Some(campaign) => html! { <p class="pg-note" id="rf-enrolled-terms">{ format!("Welcome reward: {}. Claim it before {}. The offer has limited room, so a reward is not certain until it is paid.", chips(campaign.welcome), utc_minute(campaign.ends)) }</p> },
                                None => html! { <p class="pg-note" id="rf-enrolled-ended">{"This offer is not listed as running any more: it may have ended, been paused or run out. A claim may be refused."}</p> },
                            } }
                            if !enrollment.verified {
                                <p class="pg-note" id="rf-needs-verify">
                                    {"Verify the email address you registered with before claiming. "}
                                    <Link<AppRoute> to={AppRoute::Profile}>{"Open Account security"}</Link<AppRoute>>
                                </p>
                            }
                            if progress.is_some() && !qualified {
                                <p class="pg-note" id="rf-needs-play">{"Keep playing public cash games; then check your progress here. Progress is counted after a hand has settled."}</p>
                            }
                            <div class="rf-actions">
                                <button type="button" class="btn btn-primary" id="rf-claim" onclick={claim.clone()} disabled={!ready || claim_working} aria-busy={claim_working.to_string()}>
                                    { if claim_working { "Claiming…" } else { "Claim my welcome reward" } }
                                </button>
                                <button type="button" class="btn btn-secondary" id="rf-refresh" onclick={refresh.clone()} disabled={*reading}>
                                    { if *reading { "Checking…" } else { "Check my progress" } }
                                </button>
                            </div>
                        </>
                    }
                }
            } }
            if let Step::Refused(refusal) = &*claim_step {
                <p class="rf-refused" id="rf-claim-refused" role="alert"
                    data-refusal={ match refusal {
                        Refusal::AwardPending(_) => "pending",
                        Refusal::PlayRequired => "play",
                        Refusal::RewardUnavailable => "unavailable",
                        Refusal::VerificationRequired => "verify",
                        Refusal::Paused(_) => "paused",
                        Refusal::Busy(_) => "busy",
                        Refusal::Unreachable => "unreachable",
                        _ => "other",
                    } }>
                    {refusal.text()}
                </p>
            }
        </section>
    };

    html! {
        <main class="sp-page pg-page rf-page" id="main-content">
            { header }
            <section class="pg-card rf-card" id="rf-stats" aria-labelledby="rf-stats-title">
                <h2 id="rf-stats-title">{"Your invitations so far"}</h2>
                <dl class="rf-totals">
                    <div><dt>{"Sign-ups with your code"}</dt><dd id="rf-signups">{board.signups}</dd></div>
                    <div><dt>{"Rewarded referrals"}</dt><dd id="rf-conversions">{board.conversions}</dd></div>
                    <div><dt>{"Bonus earned"}</dt><dd id="rf-earned">{chips(board.earned)}</dd></div>
                </dl>
                <p class="pg-note">{"You see counts only, never who signed up. A bonus is paid to you automatically in the same step in which a player you invited claims their welcome reward; there is nothing for you to claim for them."}</p>
            </section>
            { personal_card }
            { offers_card }
            { mine_card }
            <section class="pg-card rf-card" id="rf-conditions" aria-labelledby="rf-conditions-title">
                <h2 id="rf-conditions-title">{"What a new player has to do"}</h2>
                <ol class="rf-steps">
                    <li>{"Create their account from an offer link (the codes are shown on the registration form for review). An existing account cannot add a code later."}</li>
                    <li>{"Verify the email address they registered with. For a referral bonus, the inviter's email must be verified too."}</li>
                    <li id="rf-conditions-text">{ format!("Play {}", conditions_text(&board.conditions)) }</li>
                    <li>{"Claim the reward on this page while the offer is running and still has room."}</li>
                </ol>
                <p class="pg-note">{"A qualifying hand is a settled hand at a public cash table in which the new player and at least one opponent each put chips in by choice. Blinds alone, unfinished hands, private rooms, clubs, tournaments and hands with the inviter do not count on their own. One reward per player and per mailbox; accounts must be separate people."}</p>
            </section>
        </main>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn campaign(limit: bool, link: &str) -> Campaign {
        Campaign { code: "SPRING".into(), title: "Spring".into(), starts: 0.0, ends: 1.0, welcome: 500, bonus: 200, per_sponsor: 5, referral_limit_reached: limit, link: Some(link.into()) }
    }

    #[test]
    fn links_are_labelled_for_what_they_carry() {
        let both = "/?campaignCode=SPRING&referralCode=0123456789abcdef0123";
        assert_eq!(link_kind(&campaign(false, both), true), LinkKind::Referral);
        assert_eq!(link_kind(&campaign(true, "/?campaignCode=SPRING"), true), LinkKind::Direct);
        assert_eq!(link_kind(&campaign(false, "/?campaignCode=SPRING"), false), LinkKind::OfferOnly);
        // A code exists but the server left it out of this link: say what the link is.
        assert_eq!(link_kind(&campaign(false, "/?campaignCode=SPRING"), true), LinkKind::OfferOnly);
    }

    #[test]
    fn amounts_are_play_chips_never_money() {
        assert_eq!(chips(1), "1 play chip");
        assert!(chips(2000).ends_with(" play chips") && !chips(2000).contains('$'));
        assert_eq!(
            conditions_text(&referral::Conditions { hands: 5, opponents: 2, window: 100 }),
            "5 qualifying hands against at least 2 different opponents, among your latest 100 hands since you signed up."
        );
    }
}
