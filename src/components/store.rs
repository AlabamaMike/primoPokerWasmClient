// /store: the rewards store. Reward points (never chips, never money) are
// earned for unlocked challenge rewards and redeemed for store designs, a
// timed membership or tournament tickets.
//
// What this page must never do:
// * show a payment control of any kind (the service takes no payment and
//   `checkout` is false; this page has nothing to render for it);
// * move points without the player confirming the exact amount;
// * repeat a point-moving request by itself. A request that got no answer
//   is kept with its idempotency key; the player may send the SAME request
//   again or check the account first, and nothing new can be started
//   until that is settled.
use gloo_events::EventListener;
use gloo_timers::callback::Interval;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;
use yew_router::prelude::Link;

use crate::components::cosmetics::{FramedAvatar, TitleText};
use crate::services::challenge_service::{self as challenges, CHALLENGES_EVENT};
use crate::services::economy_service::{
    self as economy, points_text, signed_points, Account, Entry, Item, Offer, OfferKind, Refusal, ECONOMY_EVENT, PREMIUM_SKU,
};
use crate::types::AppRoute;

/// How often times on the page (expiry, refund deadlines) are re-checked.
const TICK_MS: u32 = 20_000;
/// The most items an account can hold.
const INVENTORY_LIMIT: usize = 24;

fn utc_minute(millis: f64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis as i64)
        .map(|moment| moment.format("%-d %b %Y, %H:%M UTC").to_string())
        .unwrap_or_default()
}

/// The kept economy account, re-rendered whenever it changes. Starts a
/// read when the component appears (unless one was read a moment ago).
#[hook]
pub fn use_economy() -> Option<Account> {
    let update = use_force_update();
    use_effect_with((), move |_| {
        economy::ensure();
        let listener = web_sys::window().map(|window| EventListener::new(&window, ECONOMY_EVENT, move |_| update.force_update()));
        move || drop(listener)
    });
    economy::account()
}

/// The current time, refreshed every `TICK_MS`.
#[hook]
pub fn use_now() -> f64 {
    let now = use_state(js_sys::Date::now);
    {
        let now = now.clone();
        use_effect_with((), move |_| {
            let interval = Interval::new(TICK_MS, move || now.set(js_sys::Date::now()));
            move || drop(interval)
        });
    }
    *now
}

/// One point-moving action of the player, with the key it keeps for life.
#[derive(Clone, PartialEq, Debug)]
pub enum Action {
    Redeem { sku: String, name: String, points: u64 },
    Refund { order_id: String, name: String, points: u64 },
}

#[derive(Clone, PartialEq)]
struct Pending {
    action: Action,
    key: String,
    /// When it was first sent (to look for it in the history).
    started: f64,
}

/// Whether the account shows that `action` was carried out after `started`
/// (a little slack for clock differences). `None` means it cannot be told.
pub fn settled(account: &Account, action: &Action, started: f64) -> bool {
    let since = started - 120_000.0;
    account.history.iter().any(|entry| {
        entry.time >= since
            && match action {
                Action::Redeem { sku, .. } => entry.kind == "redeem" && entry.sku.as_deref() == Some(sku.as_str()),
                Action::Refund { order_id, .. } => entry.kind == "refund" && entry.order_id.as_deref() == Some(order_id.as_str()),
            }
    })
}

/// The question put to the player before a redemption.
pub fn redeem_question(offer: &Offer, balance: u64) -> String {
    format!(
        "Redeem {} for {}? You have {}; {} will be left.",
        offer.name,
        points_text(offer.points),
        points_text(balance),
        points_text(balance.saturating_sub(offer.points))
    )
}

/// Why an offer cannot be redeemed right now, if it cannot.
pub fn blocked(account: &Account, offer: &Offer, now: f64) -> Option<String> {
    if offer.kind == OfferKind::Other {
        return Some("This version of the app cannot redeem this item.".to_string());
    }
    if !account.enabled {
        return Some("Paused".to_string());
    }
    if offer.kind != OfferKind::Ticket && account.holds(&offer.sku, now) {
        return Some("You hold this".to_string());
    }
    if account.items.len() >= INVENTORY_LIMIT {
        return Some(format!("You hold the most items allowed ({})", INVENTORY_LIMIT));
    }
    if account.points < offer.points {
        return Some(format!("{} more needed", points_text(offer.points - account.points)));
    }
    None
}

fn preview(offer: &Offer, account: &Account) -> Html {
    match offer.kind {
        OfferKind::Frame => html! { <FramedAvatar frame={Some(offer.sku.clone())} initial="P" class="rs-preview-avatar" /> },
        OfferKind::Title => html! { <span class="rs-preview-title"><TitleText title={Some(offer.sku.clone())} /></span> },
        OfferKind::Premium => {
            let frame = account.premium_style.iter().find(|style| style.slot == challenges::Slot::Frame).map(|style| style.id.clone());
            let title = account.premium_style.iter().find(|style| style.slot == challenges::Slot::Title).map(|style| style.id.clone());
            html! {
                <span class="rs-preview-premium">
                    <FramedAvatar {frame} initial="P" class="rs-preview-avatar" />
                    <TitleText {title} />
                </span>
            }
        }
        OfferKind::Ticket => html! { <span class="rs-preview-ticket" aria-hidden="true">{"Ticket"}</span> },
        OfferKind::Other => html! {},
    }
}

fn item_state(item: &Item, now: f64) -> (&'static str, String) {
    if item.held {
        ("held", "In use for a tournament registration. It comes back if you withdraw or the tournament is cancelled before play.".to_string())
    } else if item.expired(now) {
        ("expired", "Expired".to_string())
    } else if item.refundable(now) {
        ("refundable", format!("Refundable until {}", utc_minute(item.refundable_until)))
    } else {
        ("kept", "Past its refund deadline".to_string())
    }
}

/// The sentence for 409 `REWARD_LOCKED`: what unlocks the reward, when
/// the challenge catalog says.
fn locked_text(name: &str, objective: Option<&str>) -> String {
    match objective {
        Some(objective) => format!("{} is not unlocked on your account yet, so it earned no points. It unlocks with: {}. Your challenge rewards are being read again.", name, objective),
        None => format!("{} is not unlocked on your account yet, so it earned no points. See Challenges for what unlocks it. Your challenge rewards are being read again.", name),
    }
}

#[function_component(StorePage)]
pub fn store_page() -> Html {
    let account = use_economy();
    let now = use_now();
    // Which challenge rewards are unlocked (the server checks again).
    let unlocked = use_state(|| None::<Vec<String>>);
    let names = use_state(challenges::known_catalog);
    // The offer or item whose confirmation is open.
    let asking = use_state(|| None::<Action>);
    let pending = use_state(|| None::<Pending>);
    let working = use_state(|| false);
    // True once the account was read again after an unanswered request.
    let checked = use_state(|| false);
    let receipt = use_state(|| None::<(Action, Entry)>);
    let refused = use_state(|| None::<Refusal>);
    let earning = use_state(|| None::<String>);
    let earn_note = use_state(|| None::<(String, bool)>);
    // Reward ids the server answered `REWARD_INVALID` for in this visit.
    let dropped = use_state(Vec::<String>::new);

    // Challenge rewards: read on arrival and whenever they change.
    {
        let (unlocked, names) = (unlocked.clone(), names.clone());
        use_effect_with((), move |_| {
            let read = {
                let (unlocked, names) = (unlocked.clone(), names.clone());
                move || {
                    let (unlocked, names) = (unlocked.clone(), names.clone());
                    spawn_local(async move {
                        if let Ok(catalog) = challenges::catalog().await {
                            names.set(Some(catalog));
                        }
                        if let Ok(board) = challenges::board().await {
                            unlocked.set(Some(board.inventory.iter().map(|owned| owned.id.clone()).collect()));
                        }
                    });
                }
            };
            read();
            let listener = web_sys::window().map(|window| EventListener::new(&window, CHALLENGES_EVENT, move |_| read()));
            move || drop(listener)
        });
    }

    // A request without an answer is settled as soon as the account shows it.
    // (Only a read made after the failure counts: `checked`.)
    let found = use_state(|| None::<Action>);
    {
        let (pending, refused, found) = (pending.clone(), refused.clone(), found.clone());
        let seen = account.clone();
        use_effect_with((account.clone(), *checked), move |(_, checked)| {
            if let (Some(waiting), Some(account), true) = (&*pending, &seen, *checked) {
                if settled(account, &waiting.action, waiting.started) {
                    found.set(Some(waiting.action.clone()));
                    pending.set(None);
                    refused.set(None);
                }
            }
        });
    }

    let send = {
        let (pending, working, receipt, refused, checked, asking, found) =
            (pending.clone(), working.clone(), receipt.clone(), refused.clone(), checked.clone(), asking.clone(), found.clone());
        Callback::from(move |request: Pending| {
            if *working {
                return;
            }
            working.set(true);
            refused.set(None);
            receipt.set(None);
            found.set(None);
            asking.set(None);
            checked.set(false);
            pending.set(Some(request.clone()));
            let (pending, working, receipt, refused) = (pending.clone(), working.clone(), receipt.clone(), refused.clone());
            spawn_local(async move {
                let answer = match &request.action {
                    Action::Redeem { sku, points, .. } => economy::redeem(sku, *points, &request.key).await,
                    Action::Refund { order_id, .. } => economy::refund(order_id, &request.key).await,
                };
                match answer {
                    Ok(entry) => {
                        receipt.set(Some((request.action.clone(), entry)));
                        pending.set(None);
                    }
                    // No answer: the request stays, with its key.
                    Err(Refusal::Unreachable) => refused.set(Some(Refusal::Unreachable)),
                    // Asked to wait: nothing was done, and the same request
                    // can be sent again by the player.
                    Err(refusal @ Refusal::Busy(_)) => refused.set(Some(refusal)),
                    Err(refusal) => {
                        refused.set(Some(refusal));
                        pending.set(None);
                    }
                }
                working.set(false);
            });
        })
    };

    let confirm = {
        let (asking, send) = (asking.clone(), send.clone());
        Callback::from(move |_: MouseEvent| {
            if let Some(action) = (*asking).clone() {
                // One key per confirmed action, made here and nowhere else.
                send.emit(Pending { action, key: economy::new_key(), started: js_sys::Date::now() });
            }
        })
    };
    let cancel = {
        let asking = asking.clone();
        Callback::from(move |_: MouseEvent| asking.set(None))
    };
    let resend = {
        let (pending, send) = (pending.clone(), send.clone());
        Callback::from(move |_: MouseEvent| {
            if let Some(request) = (*pending).clone() {
                send.emit(request);
            }
        })
    };
    let check = {
        let (checked, working) = (checked.clone(), working.clone());
        Callback::from(move |_: MouseEvent| {
            if *working {
                return;
            }
            working.set(true);
            let (checked, working) = (checked.clone(), working.clone());
            spawn_local(async move {
                if economy::load(true).await.is_ok() {
                    checked.set(true);
                }
                working.set(false);
            });
        })
    };
    let forget = {
        let (pending, refused) = (pending.clone(), refused.clone());
        Callback::from(move |_: MouseEvent| {
            pending.set(None);
            refused.set(None);
        })
    };
    let earn = {
        let (earning, earn_note, dropped) = (earning.clone(), earn_note.clone(), dropped.clone());
        Callback::from(move |(reward_id, name): (String, String)| {
            if earning.is_some() {
                return;
            }
            earning.set(Some(reward_id.clone()));
            earn_note.set(None);
            let (earning, earn_note, dropped) = (earning.clone(), earn_note.clone(), dropped.clone());
            spawn_local(async move {
                match economy::earn(&reward_id).await {
                    Ok(entry) => earn_note.set(Some((format!("{} collected for {}.", signed_points(entry.amount), name), false))),
                    // A known reward that is not unlocked: say what unlocks it.
                    Err(economy::Refusal::RewardLocked) => {
                        let objective = match challenges::catalog().await {
                            Ok(catalog) => catalog.source_of(&reward_id),
                            Err(_) => challenges::known_catalog().and_then(|catalog| catalog.source_of(&reward_id)),
                        };
                        earn_note.set(Some((locked_text(&name, objective.as_deref()), true)));
                    }
                    // Unknown to the server: off the list (the catalog is
                    // already being read again by the service).
                    Err(refusal @ economy::Refusal::RewardInvalid) => {
                        let mut gone = (*dropped).clone();
                        if !gone.contains(&reward_id) {
                            gone.push(reward_id.clone());
                        }
                        dropped.set(gone);
                        earn_note.set(Some((refusal.text(), true)));
                    }
                    Err(refusal) => earn_note.set(Some((refusal.text(), true))),
                }
                earning.set(None);
            });
        })
    };
    let retry_read = Callback::from(|_: MouseEvent| economy::refresh());

    let header = html! {
        <header class="pg-header rs-header">
            <h1>{"Rewards store"}</h1>
            <p class="rs-intro">{"Reward points are earned in the app and spent here. They are not chips and not money: they cannot be bought, transferred or cashed out, and they do not expire."}</p>
        </header>
    };

    let Some(account) = account else {
        return html! {
            <main class="sp-page pg-page rs-page" id="main-content">
                { header }
                { match economy::failure() {
                    Some(refusal) if !economy::loading() => html! {
                        <div class="pg-card rs-card" id="rs-failed" role="alert">
                            <p>{refusal.text()}</p>
                            <button type="button" class="btn btn-secondary" id="rs-retry" onclick={retry_read}>{"Try again"}</button>
                        </div>
                    },
                    _ => html! { <p class="rs-loading" id="rs-loading" role="status">{"Reading your points…"}</p> },
                } }
            </main>
        };
    };

    let busy = *working;
    let locked = pending.is_some();
    let name_of = |id: &str| (*names).as_ref().and_then(|catalog| catalog.cosmetic(id)).map(|cosmetic| cosmetic.label()).unwrap_or_else(|| id.to_string());

    // --- Earn -------------------------------------------------------------
    let collectable: Vec<(String, u64)> = match &*unlocked {
        Some(unlocked) => account.rewards.iter().filter(|reward| unlocked.contains(&reward.reward_id) && !dropped.contains(&reward.reward_id) && account.earnable(&reward.reward_id).is_some()).map(|reward| (reward.reward_id.clone(), reward.points)).collect(),
        None => Vec::new(),
    };
    let still_locked = match &*unlocked {
        Some(unlocked) => account.rewards.iter().filter(|reward| !unlocked.contains(&reward.reward_id) && account.earnable(&reward.reward_id).is_some()).count(),
        None => 0,
    };
    let earn_card = html! {
        <section class="pg-card rs-card" id="rs-earn" aria-labelledby="rs-earn-title">
            <h2 id="rs-earn-title">{"Earn points"}</h2>
            <p class="pg-note">{"Each title or frame you unlock through challenges can be collected for points once, ever. Collecting keeps the title or frame: nothing is given up. Points are only added when you press a button here."}</p>
            if unlocked.is_none() {
                <p class="rs-muted" id="rs-earn-loading" role="status">{"Reading your challenge rewards…"}</p>
            } else if collectable.is_empty() {
                <p id="rs-earn-none">
                    { if still_locked > 0 {
                        format!("Nothing to collect right now. {} more challenge {} can earn points once unlocked. ", still_locked, if still_locked == 1 { "reward" } else { "rewards" })
                    } else {
                        "Nothing to collect: every challenge reward that earns points has been collected. ".to_string()
                    } }
                    <Link<AppRoute> to={AppRoute::Challenges}>{"See challenges"}</Link<AppRoute>>
                </p>
            } else {
                <ul class="rs-earn-list">
                    { for collectable.iter().map(|(reward_id, points)| {
                        let name = name_of(reward_id);
                        let onclick = {
                            let (earn, reward_id, name) = (earn.clone(), reward_id.clone(), name.clone());
                            Callback::from(move |_: MouseEvent| earn.emit((reward_id.clone(), name.clone())))
                        };
                        let this = earning.as_deref() == Some(reward_id.as_str());
                        html! {
                            <li class="rs-earn-item" data-reward={reward_id.clone()}>
                                <span class="rs-earn-name">{name.clone()}<span class="rs-muted">{" · unlocked"}</span></span>
                                <button type="button" class="btn btn-primary rs-collect" {onclick} disabled={earning.is_some()} aria-busy={this.to_string()}
                                    aria-label={format!("Collect {} for the {}", points_text(*points), name)}>
                                    { if this { "Collecting…".to_string() } else { format!("Collect {}", points_text(*points)) } }
                                </button>
                            </li>
                        }
                    }) }
                </ul>
            }
            if let Some((text, bad)) = &*earn_note {
                <p class={classes!("rs-result", bad.then_some("refused"))} id="rs-earn-result" role={ if *bad { "alert" } else { "status" } }>{text.clone()}</p>
            }
        </section>
    };

    // --- The request in flight or without an answer -----------------------
    let action_words = |action: &Action| match action {
        Action::Redeem { name, points, .. } => format!("redeem {} for {}", name, points_text(*points)),
        Action::Refund { name, points, .. } => format!("return {} for {}", name, points_text(*points)),
    };
    let pending_panel = match (&*pending, busy) {
        (Some(request), false) => html! {
            <section class="pg-card rs-card rs-pending" id="rs-pending" role="alert" aria-labelledby="rs-pending-title">
                <h2 id="rs-pending-title">{"A request has no answer yet"}</h2>
                <p id="rs-pending-text">
                    { match &*refused {
                        Some(refusal @ Refusal::Busy(_)) => format!("Your request to {} was not carried out: {}", action_words(&request.action), refusal.text()),
                        _ => format!("Your request to {} was sent, but no answer came back, so this app does not know whether it was carried out. It cannot be carried out twice: sending it again repeats the same request, not a new one.", action_words(&request.action)),
                    } }
                </p>
                if *checked {
                    <p class="pg-note" id="rs-pending-checked">{"Your points and items were read again and do not show this request, so it was most likely not carried out. You can send it again or drop it."}</p>
                }
                <div class="rs-actions">
                    <button type="button" class="btn btn-primary" id="rs-resend" onclick={resend}>{"Send the same request again"}</button>
                    <button type="button" class="btn btn-secondary" id="rs-check" onclick={check}>{"Check my points and items"}</button>
                    <button type="button" class="btn btn-secondary" id="rs-forget" onclick={forget} disabled={!*checked}
                        title={ if *checked { "" } else { "Check your points and items first" } }>{"Drop this request"}</button>
                </div>
            </section>
        },
        _ => html! {},
    };

    let result_panel = html! {
        <>
            if let Some((action, entry)) = &*receipt {
                <section class="pg-card rs-card rs-receipt" id="rs-receipt" role="status" data-kind={entry.kind.clone()}>
                    <p class="rs-receipt-head">
                        { match action {
                            Action::Redeem { name, .. } => format!("Redeemed: {}. {}.", name, signed_points(entry.amount)),
                            Action::Refund { name, .. } => format!("Returned: {}. {}.", name, signed_points(entry.amount)),
                        } }
                    </p>
                    <p class="pg-note">
                        { format!("Balance right after: {}. ", points_text(entry.balance.max(0) as u64)) }
                        if let Some(order) = &entry.order_id {
                            {"Order "}<span class="rs-mono" id="rs-receipt-order">{order.clone()}</span>{". "}
                        }
                        { match action {
                            Action::Redeem { .. } => format!("You can return it for the same points within {} hours, unless it has been used.", account.refund_hours),
                            Action::Refund { .. } => "The item has left your account.".to_string(),
                        } }
                    </p>
                </section>
            }
            if let Some(action) = &*found {
                <p class="rs-result" id="rs-found" role="status">
                    { format!("It went through: your points history shows the request to {}. Nothing needs to be sent again.", action_words(action)) }
                </p>
            }
            if let (Some(refusal), None) = (&*refused, &*pending) {
                <p class="rs-result refused" id="rs-refused" role="alert"
                    data-refusal={ match refusal {
                        Refusal::StorePaused => "paused", Refusal::OfferChanged => "changed", Refusal::KeyUsed => "key",
                        Refusal::AlreadyOwned => "owned", Refusal::InventoryFull => "full", Refusal::InsufficientPoints => "points",
                        Refusal::RefundUnavailable => "refund", Refusal::Invalid => "invalid", Refusal::Paused(_) => "launch", _ => "other",
                    } }>
                    {refusal.text()}
                </p>
            }
        </>
    };

    // --- Offers -----------------------------------------------------------
    let offers_card = html! {
        <section class="pg-card rs-card" id="rs-offers" aria-labelledby="rs-offers-title">
            <h2 id="rs-offers-title">{"Offers"}</h2>
            if !account.enabled {
                <p class="rs-paused" id="rs-paused" role="status">{economy::STORE_PAUSED_TEXT}{" You can still collect points."}</p>
            }
            if account.offers.is_empty() {
                <p id="rs-no-offers">{"The server lists no offers right now."}</p>
            }
            <ul class="rs-offer-list">
                { for account.offers.iter().map(|offer| {
                    let reason = blocked(&account, offer, now);
                    let open = matches!(&*asking, Some(Action::Redeem { sku, .. }) if *sku == offer.sku);
                    let ask = {
                        let (asking, offer) = (asking.clone(), offer.clone());
                        Callback::from(move |_: MouseEvent| asking.set(Some(Action::Redeem { sku: offer.sku.clone(), name: offer.name.clone(), points: offer.points })))
                    };
                    html! {
                        <li class="rs-offer" data-sku={offer.sku.clone()} data-blocked={reason.is_some().to_string()}>
                            <div class="rs-offer-main">
                                { preview(offer, &account) }
                                <div class="rs-offer-text">
                                    <h3 class="rs-offer-name">{offer.name.clone()}</h3>
                                    <p class="rs-offer-gives">{offer.gives()}</p>
                                </div>
                                <p class="rs-price"><span class="sr-only">{"Price: "}</span>{points_text(offer.points)}</p>
                            </div>
                            if open {
                                <div class="rs-confirm" role="group" aria-label={format!("Confirm redeeming {}", offer.name)}>
                                    <p class="rs-question">{redeem_question(offer, account.points)}</p>
                                    <p class="pg-note">{ format!("Points only: no chips and no money are involved. You can return it for the same points within {} hours, unless it has been used.", account.refund_hours) }</p>
                                    <div class="rs-actions">
                                        <button type="button" class="btn btn-primary rs-confirm-yes" onclick={confirm.clone()} disabled={busy || locked || reason.is_some()}>
                                            { format!("Yes, redeem for {}", points_text(offer.points)) }
                                        </button>
                                        <button type="button" class="btn btn-secondary rs-confirm-no" onclick={cancel.clone()} disabled={busy}>{"No, keep my points"}</button>
                                    </div>
                                </div>
                            } else {
                                <div class="rs-offer-foot">
                                    if let Some(reason) = &reason {
                                        <span class="rs-reason">{reason.clone()}</span>
                                    }
                                    <button type="button" class="btn btn-secondary rs-redeem" onclick={ask} disabled={busy || locked || reason.is_some()}
                                        aria-label={format!("Redeem {} for {}", offer.name, points_text(offer.points))}>
                                        {"Redeem…"}
                                    </button>
                                </div>
                            }
                        </li>
                    }
                }) }
            </ul>
        </section>
    };

    // --- Items ------------------------------------------------------------
    let items_card = html! {
        <section class="pg-card rs-card" id="rs-items" aria-labelledby="rs-items-title">
            <h2 id="rs-items-title">{"Your items"}<span class="rs-count">{ format!(" · {} of {}", account.items.len(), INVENTORY_LIMIT) }</span></h2>
            if account.items.is_empty() {
                <p id="rs-no-items">{"You hold no store items."}</p>
            } else {
                <ul class="rs-item-list">
                    { for account.items.iter().map(|item| {
                        let name = account.product_name(&item.sku);
                        let (state, words) = item_state(item, now);
                        let open = matches!(&*asking, Some(Action::Refund { order_id, .. }) if *order_id == item.id);
                        let ask = {
                            let (asking, item, name) = (asking.clone(), item.clone(), name.clone());
                            Callback::from(move |_: MouseEvent| asking.set(Some(Action::Refund { order_id: item.id.clone(), name: name.clone(), points: item.cost })))
                        };
                        html! {
                            <li class="rs-item" data-order={item.id.clone()} data-sku={item.sku.clone()} data-state={state}>
                                <div class="rs-item-text">
                                    <h3 class="rs-item-name">{name.clone()}</h3>
                                    <dl class="rs-facts">
                                        <div><dt>{"Redeemed"}</dt><dd>{ format!("{} for {}", utc_minute(item.created), points_text(item.cost)) }</dd></div>
                                        <div><dt>{"Lasts"}</dt><dd class="rs-expires">{ match item.expires {
                                            Some(expires) => format!("Until {}", utc_minute(expires)),
                                            None => "No end date".to_string(),
                                        } }</dd></div>
                                        <div><dt>{"Refund"}</dt><dd class="rs-item-state">{words}</dd></div>
                                    </dl>
                                    { if item.is_ticket() {
                                        html! { <p class="pg-note">{"Use it when you register for a public tournament with a 100-chip buy-in: choose the ticket there. "}<Link<AppRoute> to={AppRoute::Tournaments}>{"Tournaments"}</Link<AppRoute>></p> }
                                    } else if item.sku == PREMIUM_SKU {
                                        html! { <p class="pg-note">{"Its frame and title can be worn while it lasts. They change how you look and nothing about play. "}<Link<AppRoute> to={AppRoute::Profile}>{"Choose what to wear on your profile"}</Link<AppRoute>></p> }
                                    } else {
                                        html! { <p class="pg-note"><Link<AppRoute> to={AppRoute::Profile}>{"Choose what to wear on your profile"}</Link<AppRoute>></p> }
                                    } }
                                </div>
                                if open {
                                    <div class="rs-confirm" role="group" aria-label={format!("Confirm returning {}", name)}>
                                        <p class="rs-question">{ format!("Return {} and get {} back? The item leaves your account; if you are wearing it, it comes off.", name, points_text(item.cost)) }</p>
                                        <div class="rs-actions">
                                            <button type="button" class="btn btn-primary rs-confirm-yes" onclick={confirm.clone()} disabled={busy || locked}>
                                                { format!("Yes, return it for {}", points_text(item.cost)) }
                                            </button>
                                            <button type="button" class="btn btn-secondary rs-confirm-no" onclick={cancel.clone()} disabled={busy}>{"No, keep it"}</button>
                                        </div>
                                    </div>
                                } else if state == "refundable" {
                                    <button type="button" class="btn btn-secondary rs-refund" onclick={ask} disabled={busy || locked}
                                        aria-label={format!("Return {} for {}", name, points_text(item.cost))}>
                                        {"Return for points…"}
                                    </button>
                                }
                            </li>
                        }
                    }) }
                </ul>
            }
            if let Some(until) = account.premium_until.filter(|until| *until > now) {
                <p class="pg-note" id="rs-premium-until">{ format!("Membership designs are yours to wear until {}. Nothing renews by itself.", utc_minute(until)) }</p>
            }
        </section>
    };

    // --- History ----------------------------------------------------------
    let history_card = html! {
        <section class="pg-card rs-card" id="rs-history" aria-labelledby="rs-history-title">
            <h2 id="rs-history-title">{"Points history"}</h2>
            if account.history.is_empty() {
                <p id="rs-no-history">{"Nothing yet."}</p>
            } else {
                <div class="rs-table-wrap">
                    <table class="rs-table">
                        <caption class="sr-only">{"Your latest point changes, newest first (40 at most)"}</caption>
                        <thead><tr><th scope="col">{"When"}</th><th scope="col">{"What"}</th><th scope="col">{"Points"}</th><th scope="col">{"Balance"}</th></tr></thead>
                        <tbody>
                            { for account.history.iter().map(|entry| html! {
                                <tr data-kind={entry.kind.clone()} data-entry={entry.id.clone()}>
                                    <td>{utc_minute(entry.time)}</td>
                                    <td>
                                        {entry.kind_label()}
                                        if let Some(sku) = &entry.sku {
                                            { format!(" · {}", account.product_name(sku)) }
                                        }
                                    </td>
                                    <td class="rs-amount">{signed_points(entry.amount)}</td>
                                    <td>{entry.balance}</td>
                                </tr>
                            }) }
                        </tbody>
                    </table>
                </div>
                <p class="pg-note">{"The newest 40 entries. Using, holding, returning a ticket to you and expiry move no points."}</p>
            }
        </section>
    };

    html! {
        <main class="sp-page pg-page rs-page" id="main-content">
            { header }
            <section class="pg-card rs-card rs-balance" id="rs-balance" aria-labelledby="rs-balance-title">
                <h2 id="rs-balance-title">{"Your reward points"}</h2>
                <p class="rs-points"><span id="rs-points" data-points={account.points.to_string()}>{account.points}</span>{ if account.points == 1 { " point" } else { " points" } }</p>
                <p class="pg-note" id="rs-separate">{"Points are counted separately from your bankroll of play chips. Nothing here uses or adds chips."}</p>
            </section>
            { pending_panel }
            { result_panel }
            { earn_card }
            { offers_card }
            { items_card }
            { history_card }
        </main>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(enabled: bool, points: u64) -> Account {
        Account::parse(&json!({
            "enabled": enabled, "points": points, "earned": [], "history": [
                {"id": "h1", "time": 500_000.0, "kind": "redeem", "amount": -50, "balance": 0, "sku": "velvet", "orderId": "o1"}
            ],
            "items": [{"id": "o1", "sku": "velvet", "cost": 50, "created": 500_000.0, "expires": null, "held": false, "refundableUntil": 86_900_000.0}],
            "styles": ["velvet"], "premiumUntil": null, "refundHours": 24, "checkout": false, "premiumStyle": [], "rewards": [],
            "offers": [
                {"sku": "velvet", "name": "Velvet", "kind": "frame", "points": 50},
                {"sku": "ocean-glass", "name": "Ocean Glass", "kind": "frame", "points": 75},
                {"sku": "entry-100", "name": "Ticket", "kind": "ticket", "points": 100, "days": 30, "entry": 100}
            ]
        }))
        .expect("account")
    }

    #[test]
    fn an_offer_says_why_it_cannot_be_redeemed() {
        let open = account(true, 80);
        let offer = |sku: &str| open.offer(sku).cloned().unwrap();
        assert_eq!(blocked(&open, &offer("velvet"), 600_000.0).as_deref(), Some("You hold this"));
        assert_eq!(blocked(&open, &offer("ocean-glass"), 600_000.0), None);
        assert_eq!(blocked(&open, &offer("entry-100"), 600_000.0).as_deref(), Some("20 points more needed"));
        let paused = account(false, 500);
        assert_eq!(blocked(&paused, &offer("ocean-glass"), 600_000.0).as_deref(), Some("Paused"));
    }

    #[test]
    fn the_question_names_the_exact_price_and_what_is_left() {
        let open = account(true, 125);
        let text = redeem_question(open.offer("ocean-glass").unwrap(), open.points);
        assert_eq!(text, "Redeem Ocean Glass for 75 points? You have 125 points; 50 points will be left.");
        assert!(!text.contains('$'));
    }

    #[test]
    fn an_unanswered_request_is_settled_only_by_its_own_entry() {
        let open = account(true, 0);
        let redeem = Action::Redeem { sku: "velvet".into(), name: "Velvet".into(), points: 50 };
        assert!(settled(&open, &redeem, 500_500.0));
        // An older redemption of the same product is not this request.
        assert!(!settled(&open, &redeem, 900_000.0));
        assert!(!settled(&open, &Action::Redeem { sku: "ocean-glass".into(), name: "x".into(), points: 75 }, 500_500.0));
        assert!(!settled(&open, &Action::Refund { order_id: "o1".into(), name: "Velvet".into(), points: 50 }, 500_500.0));
    }

    #[test]
    fn a_locked_reward_names_what_unlocks_it() {
        let text = locked_text("Regular", Some("Daily challenge \"Daily deal\""));
        assert!(text.contains("Regular") && text.contains("Daily deal") && !text.contains('$'));
        assert!(locked_text("Regular", None).contains("Challenges"));
    }
}
