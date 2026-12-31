// Profile page: account details from `/api/players/me`, bankroll from
// `/api/wallet`, transaction history from `/api/wallet/transactions`.
//
// Only what the backend really stores can be edited: `PUT /api/players/me`
// persists `username` and `email`; `PUT /api/profiles/me` persists the display
// name, bio and public/private flag. On a backend without profiles the display
// name falls back to a per-browser setting. Chips are added and removed with
// `/api/wallet/deposit` and `/api/wallet/withdraw`.
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::auth::{use_focus_request, FormField, NETWORK_DOWN_MESSAGE};
use crate::services::auth_service::{
    self, BalanceAfter, ProfileChange, ServerProfile, Statistics, Wallet, WalletTransaction, STATISTICS_GAME_TYPES,
    STATISTICS_PERIODS,
};
use crate::types::{AppRoute, PokerError, User};
use crate::utils::{format, validation};

/// A piece of remote data and how far along loading it is.
#[derive(Clone, PartialEq)]
enum Remote<T> {
    Loading,
    Ready(T),
    Failed(String),
}

fn describe(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::AuthenticationError(_) => "Your session has ended. Please sign in again.".to_string(),
        PokerError::GameError(message) => message.clone(),
        _ => "The server sent a reply this page did not understand.".to_string(),
    }
}

#[derive(Clone, PartialEq)]
enum Saved {
    Idle,
    Saving,
    Done(String),
    Failed(String),
}

#[function_component(ProfilePage)]
pub fn profile_page() -> Html {
    let user = use_state(auth_service::stored_user);
    let profile_error = use_state(|| None::<String>);
    let wallet = use_state(|| Remote::<Wallet>::Loading);
    let transactions = use_state(|| Remote::<Vec<WalletTransaction>>::Loading);
    // `Ready(None)`: this backend has no profile service.
    let server_profile = use_state(|| Remote::<Option<ServerProfile>>::Loading);
    // Bumping this reloads everything.
    let reload = use_state(|| 0u32);
    // Bumped when the public profile is saved or removed: the badge
    // showcase depends on there being one.
    let profile_revision = use_state(|| 0u32);

    {
        let (user, profile_error) = (user.clone(), profile_error.clone());
        let (wallet, transactions) = (wallet.clone(), transactions.clone());
        let server_profile = server_profile.clone();
        use_effect_with(*reload, move |_| {
            // Keep what is on screen while it is being re-read, so the forms
            // inside the cards keep their state.
            if !matches!(*wallet, Remote::Ready(_)) {
                wallet.set(Remote::Loading);
            }
            if !matches!(*transactions, Remote::Ready(_)) {
                transactions.set(Remote::Loading);
            }
            wasm_bindgen_futures::spawn_local(async move {
                server_profile.set(match auth_service::fetch_server_profile().await {
                    Ok(found) => Remote::Ready(found),
                    Err(error) => Remote::Failed(describe(&error)),
                });
            });
            wasm_bindgen_futures::spawn_local(async move {
                match auth_service::refresh_stored_user().await {
                    Ok(fresh) => {
                        user.set(Some(fresh));
                        profile_error.set(None);
                    }
                    Err(error) => profile_error.set(Some(describe(&error))),
                }
            });
            wasm_bindgen_futures::spawn_local(async move {
                wallet.set(match auth_service::fetch_wallet().await {
                    Ok(found) => Remote::Ready(found),
                    Err(error) => Remote::Failed(describe(&error)),
                });
            });
            wasm_bindgen_futures::spawn_local(async move {
                transactions.set(match auth_service::fetch_transactions().await {
                    Ok(found) => Remote::Ready(found),
                    Err(error) => Remote::Failed(describe(&error)),
                });
            });
        });
    }

    let on_reload = {
        let reload = reload.clone();
        Callback::from(move |_| reload.set(*reload + 1))
    };
    let on_profile_saved = {
        let (server_profile, user) = (server_profile.clone(), user.clone());
        let profile_revision = profile_revision.clone();
        Callback::from(move |saved: Option<ServerProfile>| {
            // Seats and rows show the player what others see, which depends
            // on the profile being public.
            crate::services::challenge_service::own_profile_changed(saved.as_ref().map(|profile| profile.is_public));
            server_profile.set(Remote::Ready(saved));
            user.set(auth_service::stored_user());
            profile_revision.set(profile_revision.wrapping_add(1));
        })
    };
    let on_user_changed = {
        let user = user.clone();
        Callback::from(move |changed: User| user.set(Some(changed)))
    };

    let Some(current) = (*user).clone() else {
        // The route guard normally prevents this; be safe if the session
        // disappears while the page is open.
        return html! { <Redirect<AppRoute> to={AppRoute::Login} /> };
    };
    let initial = current
        .display_name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let loading_any = *wallet == Remote::Loading || *transactions == Remote::Loading;
    let (picture, country) = match &*server_profile {
        Remote::Ready(Some(profile)) => (profile.avatar_url.clone(), profile.country_code.clone()),
        _ => (None, None),
    };
    let country_name = country.as_deref().and_then(validation::country_name);

    html! {
        <div class="profile-page">
            <header class="profile-header">
                <crate::components::cosmetics::FramedAvatar player_id={Some(current.id.to_string())} class="profile-framed">
                    <Avatar url={picture.clone()} initial={initial.clone()} />
                </crate::components::cosmetics::FramedAvatar>
                <div class="profile-identity">
                    <h1 class="profile-name">{&current.display_name}</h1>
                    <crate::components::cosmetics::TitleText player_id={Some(current.id.to_string())} class="profile-title" />
                    <p class="profile-username">{format!("@{}", current.username)}</p>
                    <p class="profile-meta">
                        {&current.email}
                        {" · Member since "}
                        {current.created_at.format("%-d %b %Y").to_string()}
                        if let Some(country_name) = country_name {
                            {" · "}<span data-testid="profile-country-name">{country_name}</span>
                        }
                    </p>
                    <crate::components::progression::MyFeaturedBadges refresh={reload.wrapping_add(*profile_revision)} />
                </div>
                <div class="profile-header-actions">
                    <button type="button" class="btn btn-secondary" onclick={on_reload.clone()} disabled={loading_any}>
                        { if loading_any { "Refreshing…" } else { "Refresh" } }
                    </button>
                    <SignOutButton />
                </div>
            </header>

            if let Some(error) = &*profile_error {
                <p class="error-banner" role="alert">
                    {format!("Could not refresh your account details: {}", error)}
                </p>
            }

            <div class="profile-grid">
                <section class="profile-card" aria-labelledby="bankroll-title">
                    <h2 id="bankroll-title">{"Bankroll"}</h2>
                    { match &*wallet {
                        Remote::Loading => html! { <p class="profile-muted" role="status">{"Loading bankroll…"}</p> },
                        Remote::Failed(error) => html! {
                            <div class="profile-state" role="alert">
                                <p>{format!("Could not load your bankroll: {}", error)}</p>
                                <button type="button" class="btn btn-secondary" onclick={on_reload.clone()}>{"Try again"}</button>
                            </div>
                        },
                        Remote::Ready(wallet) => html! {
                            <>
                                <p class="bankroll-amount">
                                    <span data-testid="bankroll">{format::money(wallet.spendable())}</span>
                                    <span class="bankroll-unit">{" chips"}</span>
                                </p>
                                <p class="profile-muted bankroll-caption">{"Available to play (play chips)"}</p>
                                <dl class="profile-facts">
                                    <dt>{"Reserved at tables and tournaments"}</dt>
                                    <dd><span data-testid="reserved">{format::money(wallet.reserved())}</span>{" chips"}</dd>
                                    <dt>{"Total"}</dt>
                                    <dd><span data-testid="wallet-total">{format::money(wallet.balance as i64)}</span>{" chips"}</dd>
                                </dl>
                                <ChipsForm available={wallet.spendable()} on_done={on_reload.clone()} />
                                <Link<AppRoute> to={AppRoute::Lobby} classes="btn btn-primary">{"Find a table"}</Link<AppRoute>>
                            </>
                        },
                    } }
                </section>

                <AccountForm user={current.clone()} on_saved={on_user_changed.clone()} />
                { match &*server_profile {
                    Remote::Loading => html! {
                        <section class="profile-card"><h2>{"Public profile"}</h2><p class="profile-muted" role="status">{"Loading profile…"}</p></section>
                    },
                    Remote::Ready(Some(profile)) => html! {
                        <PublicProfileForm profile={profile.clone()} on_saved={on_profile_saved.clone()} />
                    },
                    // No profile service (or it failed): the browser-only name still works.
                    Remote::Ready(None) => html! { <DisplayNameForm user={current.clone()} on_saved={on_user_changed.clone()} /> },
                    Remote::Failed(error) => html! {
                        <section class="profile-card">
                            <h2>{"Public profile"}</h2>
                            <div class="profile-state" role="alert">
                                <p>{format!("Could not load your public profile: {}", error)}</p>
                                <button type="button" class="btn btn-secondary" onclick={on_reload.clone()}>{"Try again"}</button>
                            </div>
                        </section>
                    },
                } }

                <crate::components::challenges::Collection
                    player_id={current.id.to_string()}
                    url={picture.clone()}
                    initial={initial.clone()}
                    name={current.display_name.clone()}
                    refresh={reload.wrapping_add(*profile_revision)}
                />

                <crate::components::progression::Showcase
                    class="profile-card"
                    link=true
                    refresh={reload.wrapping_add(*profile_revision)}
                />

                <StatisticsCard reload={*reload} />

                <crate::components::security::SecurityCard email={current.email.clone()} reload={*reload} />

                <section class="profile-card profile-card-wide" aria-labelledby="transactions-title">
                    <h2 id="transactions-title">{"Transactions"}</h2>
                    { match &*transactions {
                        Remote::Loading => html! { <p class="profile-muted" role="status">{"Loading transactions…"}</p> },
                        Remote::Failed(error) => html! {
                            <div class="profile-state" role="alert">
                                <p>{format!("Could not load your transactions: {}", error)}</p>
                                <button type="button" class="btn btn-secondary" onclick={on_reload}>{"Try again"}</button>
                            </div>
                        },
                        Remote::Ready(list) if list.is_empty() => html! {
                            <p class="profile-muted">{"No transactions yet. Buy-ins and cash-outs will be listed here."}</p>
                        },
                        Remote::Ready(list) => html! {
                            <div class="doc-table-wrap">
                                <table class="doc-table transactions-table">
                                    <thead>
                                        <tr>
                                            <th scope="col">{"When"}</th>
                                            <th scope="col">{"Type"}</th>
                                            <th scope="col">{"Details"}</th>
                                            <th scope="col" class="amount">{"Amount (chips)"}</th>
                                            <th scope="col" class="amount">{"Available after (chips)"}</th>
                                        </tr>
                                    </thead>
                                    <tbody>
                                        { for list.iter().map(transaction_row) }
                                    </tbody>
                                </table>
                            </div>
                        },
                    } }
                </section>
            </div>
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct AvatarProps {
    /// The picture's address from the profile, if one is set.
    url: Option<String>,
    /// Shown when there is no picture or it cannot be loaded.
    initial: String,
}

/// The player's picture. Only http(s) addresses are loaded, without sending
/// a referrer; anything else, or a picture that fails to load, falls back to
/// the initial.
#[function_component(Avatar)]
fn avatar(props: &AvatarProps) -> Html {
    let failed = use_state(|| None::<String>);
    let address = props
        .url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty() && validation::validate_avatar_url(url).is_ok())
        .filter(|url| failed.as_deref() != Some(*url))
        .map(str::to_string);
    match address {
        Some(address) => {
            let onerror = {
                let (failed, address) = (failed.clone(), address.clone());
                Callback::from(move |_: Event| failed.set(Some(address.clone())))
            };
            html! {
                <div class="profile-avatar has-picture">
                    <img
                        src={address}
                        alt=""
                        referrerpolicy="no-referrer"
                        loading="lazy"
                        decoding="async"
                        data-testid="profile-picture"
                        {onerror}
                    />
                </div>
            }
        }
        None => html! {
            <div class="profile-avatar" aria-hidden="true" data-testid="profile-initial">{props.initial.clone()}</div>
        },
    }
}

/// Split the server's per-field refusal ("Invalid profile data (countryCode:
/// ...; avatarUrl: ...)") into `(form field id, message)` pairs.
fn profile_field_errors(message: &str) -> Vec<(&'static str, String)> {
    let Some(details) = message
        .split_once('(')
        .and_then(|(_, rest)| rest.strip_suffix(')'))
    else {
        return Vec::new();
    };
    details
        .split("; ")
        .filter_map(|part| {
            let (field, reason) = part.split_once(": ")?;
            let id = match field.trim() {
                "displayName" => "profile-display-name",
                "countryCode" => "profile-country",
                "avatarUrl" => "profile-avatar",
                _ => return None,
            };
            Some((id, reason.trim().to_string()))
        })
        .collect()
}

fn transaction_row(transaction: &WalletTransaction) -> Html {
    // Newer backends sign the amount; older ones rely on the type.
    let debit = transaction.amount < 0.0 || format::is_debit(&transaction.kind);
    let amount = transaction.amount.abs().round() as i64;
    let signed = if amount == 0 {
        // For example the settlement of a tournament that paid no prize.
        format::money(0)
    } else if debit {
        format!("−{}", format::money(amount))
    } else {
        format!("+{}", format::money(amount))
    };
    let chips = |count: i64| format::money(count);
    let after = match transaction.balance_after() {
        BalanceAfter::Split { spendable, reserved, total } => html! {
            <>
                <span class="after-main" data-testid="tx-available">{chips(spendable)}</span>
                if reserved > 0 || total != spendable {
                    <span class="after-note" data-testid="tx-split">
                        {format!("{} reserved · {} total", chips(reserved), chips(total))}
                    </span>
                }
            </>
        },
        BalanceAfter::Gross(total) => html! {
            <>
                <span class="after-main" data-testid="tx-gross">{chips(total)}</span>
                <span class="after-note">{"total incl. reserved (older record)"}</span>
            </>
        },
        BalanceAfter::Unknown => html! { <span class="after-main">{"–"}</span> },
    };
    html! {
        <tr key={transaction.id.clone()}>
            <td>{format::timestamp(&transaction.timestamp)}</td>
            <td>{transaction.label()}</td>
            <td class="details">{transaction.details()}</td>
            <td class={classes!("amount", match (amount, debit) { (0, _) => "even", (_, true) => "debit", _ => "credit" })}>{signed}</td>
            <td class="amount after">{after}</td>
        </tr>
    }
}

#[derive(Properties, PartialEq)]
struct ChipsFormProps {
    /// Chips not committed to a table.
    available: i64,
    /// Called after a successful change so the page reloads wallet and history.
    on_done: Callback<MouseEvent>,
}

/// The refusal of a deposit that would pass the daily allowance
/// (`DAILY_DEPOSIT_LIMIT` with `limit` and `resetAt`). `until_reset_ms` is
/// how long until the allowance starts again, when the server said.
fn deposit_limit_text(limit: Option<u64>, until_reset_ms: Option<f64>) -> String {
    let limit = limit.map_or(validation::DEPOSIT_MAX, |limit| limit as i64);
    let again = match until_reset_ms.map(|ms| (ms / 60_000.0).ceil().max(1.0) as u64) {
        Some(minutes) if minutes < 60 => {
            format!("The allowance starts again in about {} minute{} (midnight UTC).", minutes, if minutes == 1 { "" } else { "s" })
        }
        Some(minutes) => {
            let hours = (minutes + 30) / 60;
            format!("The allowance starts again in about {} hour{} (midnight UTC).", hours, if hours == 1 { "" } else { "s" })
        }
        None => "Try a smaller amount or come back tomorrow.".to_string(),
    };
    format!(
        "This would take you past the daily deposit limit of {} chips. Nothing was added. {}",
        format::chips(limit),
        again
    )
}

/// A statistics read refused with 400 `INVALID_QUERY`: the control of the
/// filter `error.field` names (when this card has one) and what to say.
/// `None` for any other failure.
fn statistics_refusal(code: Option<&str>, field: Option<&str>) -> Option<(Option<&'static str>, String)> {
    if code != Some("INVALID_QUERY") {
        return None;
    }
    Some(match field.map(str::trim) {
        Some("period") => (Some("stats-period"), "Period: the server did not accept this choice. Choose another period.".to_string()),
        Some("gameType") => (Some("stats-game-type"), "Games: the server did not accept this choice. Choose another kind of game.".to_string()),
        // A filter this card does not have: named as plain text.
        Some(other) if !other.is_empty() => {
            let plain: String = other.chars().filter(|c| !c.is_control()).take(40).collect();
            (None, format!("The server did not accept the filter \u{201c}{}\u{201d} of this request.", plain))
        }
        _ => (None, "The server did not accept this combination of filters.".to_string()),
    })
}

fn chips_failure(error: &PokerError, adding: bool) -> String {
    let code = crate::services::api::error_code(error);
    // Deposits switched off, chip movements suspended, maintenance: the same
    // sentence as everywhere, and the status is read again so the buttons
    // follow. Nothing is sent again by itself.
    if let Some(text) = code.as_deref().and_then(crate::services::status_service::rejected) {
        return match (code.as_deref(), adding) {
            (Some("FEATURE_DISABLED"), true) => format!("{} Nothing was added.", crate::services::status_service::Feature::Deposits.off_text()),
            _ => format!("{} Nothing was {}.", text, if adding { "added" } else { "removed" }),
        };
    }
    if code.as_deref() == Some("DAILY_DEPOSIT_LIMIT") {
        let until = crate::services::api::error_reset_at(error).map(|at| at - js_sys::Date::now());
        return deposit_limit_text(crate::services::api::error_limit(error), until);
    }
    match error {
        PokerError::GameError(message) if message.contains("Endpoint not found") => {
            "This server does not support adding or removing chips.".to_string()
        }
        PokerError::GameError(message)
            if message.contains("Daily deposit limit") =>
        {
            // An answer without the code: the same words, without the time.
            deposit_limit_text(None, None)
        }
        PokerError::GameError(message) if message.contains("Idempotency key already used") => {
            "The server has already handled a different request with this reference, so nothing was changed. Refresh to see your chips, then try again.".to_string()
        }
        PokerError::GameError(message) if message.contains("Daily withdrawal limit") => {
            "This would take you past the daily withdrawal limit. Try a smaller amount or come back tomorrow.".to_string()
        }
        PokerError::GameError(message) if message.contains("Invalid deposit") || message.contains("Invalid withdraw") => {
            "The server did not accept this amount. Use a whole number of chips.".to_string()
        }
        PokerError::GameError(message) if message.contains("Insufficient") => {
            "You do not have that many chips available. Chips reserved at a table or tournament cannot be removed.".to_string()
        }
        PokerError::GameError(message) if !adding && message.contains("Failed to process") => {
            "The server could not process this withdrawal. Please try again.".to_string()
        }
        other => describe(other),
    }
}

/// Add or remove play chips.
#[function_component(ChipsForm)]
fn chips_form(props: &ChipsFormProps) -> Html {
    // The launch status decides what can be started: deposits have their own
    // switch; both directions stop for a suspension and during maintenance.
    // The balance above stays as it is.
    crate::components::status::use_status();
    let add_blocked = crate::services::status_service::feature_blocked(crate::services::status_service::Feature::Deposits);
    let remove_blocked = crate::services::status_service::funding_blocked();
    let amount = use_state(String::new);
    let error = use_state(|| None::<String>);
    let status = use_state(|| Saved::Idle);
    let busy = *status == Saved::Saving;

    let on_input = {
        let (amount, error, status) = (amount.clone(), error.clone(), status.clone());
        Callback::from(move |value: String| {
            amount.set(value);
            error.set(None);
            status.set(Saved::Idle);
        })
    };
    let run = |adding: bool| {
        let (amount, error, status) = (amount.clone(), error.clone(), status.clone());
        let (available, on_done) = (props.available, props.on_done.clone());
        Callback::from(move |event: MouseEvent| {
            event.prevent_default();
            if *status == Saved::Saving {
                return;
            }
            // Checked again at the click: the status may have changed since
            // the buttons were drawn.
            let blocked = if adding {
                crate::services::status_service::feature_blocked(crate::services::status_service::Feature::Deposits)
            } else {
                crate::services::status_service::funding_blocked()
            };
            if let Some(reason) = blocked {
                status.set(Saved::Failed(reason.to_string()));
                return;
            }
            let limit = if adding { validation::DEPOSIT_MAX } else { validation::WITHDRAW_MAX };
            let chips = match validation::parse_chip_amount(&amount, limit) {
                Ok(chips) if !adding && chips > available => {
                    error.set(Some(format!("You have {} chips available", format::chips(available))));
                    return;
                }
                Ok(chips) => chips,
                Err(message) => {
                    error.set(Some(message));
                    return;
                }
            };
            status.set(Saved::Saving);
            let (amount, status, on_done) = (amount.clone(), status.clone(), on_done.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = if adding {
                    auth_service::deposit(chips).await
                } else {
                    auth_service::withdraw(chips).await
                };
                match result {
                    Ok(()) => {
                        amount.set(String::new());
                        status.set(Saved::Done(format!(
                            "{} {} chips.",
                            if adding { "Added" } else { "Removed" },
                            format::chips(chips)
                        )));
                        on_done.emit(event);
                    }
                    Err(failure) => status.set(Saved::Failed(chips_failure(&failure, adding))),
                }
            });
        })
    };

    html! {
        <form class="profile-form chips-form" onsubmit={Callback::from(|event: SubmitEvent| event.prevent_default())} novalidate=true>
            <FormField
                id="chips-amount"
                label="Add or remove chips"
                placeholder="Amount"
                autocomplete="off"
                inputmode="numeric"
                hint={"Play chips are free. Whole chips only.".to_string()}
                value={(*amount).clone()}
                on_input={on_input}
                error={(*error).clone()}
                disabled={busy || (add_blocked.is_some() && remove_blocked.is_some())}
            />
            <div class="chips-actions">
                <button type="submit" class="btn btn-secondary" id="chips-add" onclick={run(true)} disabled={busy || add_blocked.is_some()}
                    aria-describedby={add_blocked.map(|_| "chips-blocked")}>{"Add chips"}</button>
                <button type="button" class="btn btn-secondary" id="chips-remove" onclick={run(false)} disabled={busy || remove_blocked.is_some()}
                    aria-describedby={remove_blocked.map(|_| "chips-blocked")}>{"Remove chips"}</button>
            </div>
            if let Some(reason) = remove_blocked.or(add_blocked) {
                <crate::components::status::BlockedNote id="chips-blocked" reason={reason} />
            }
            { status_line(&status) }
        </form>
    }
}

#[derive(Properties, PartialEq)]
struct StatisticsCardProps {
    /// Changes when the page is reloaded.
    reload: u32,
}

/// Statistics for a chosen period and game type.
#[function_component(StatisticsCard)]
fn statistics_card(props: &StatisticsCardProps) -> Html {
    let period = use_state(|| STATISTICS_PERIODS[0].0);
    let game_type = use_state(|| STATISTICS_GAME_TYPES[0].0);
    let statistics = use_state(|| Remote::<Statistics>::Loading);
    // Answers can arrive out of order when the selection changes quickly.
    let latest = use_mut_ref(|| 0u32);
    // The filter a 400 `INVALID_QUERY` named in `error.field`, as its control's id.
    let refused = use_state(|| None::<&'static str>);

    {
        let (statistics, latest, refused) = (statistics.clone(), latest.clone(), refused.clone());
        use_effect_with((props.reload, *period, *game_type), move |(_, period, game_type)| {
            let (period, game_type) = (*period, *game_type);
            let ticket = {
                let mut latest = latest.borrow_mut();
                *latest += 1;
                *latest
            };
            statistics.set(Remote::Loading);
            refused.set(None);
            wasm_bindgen_futures::spawn_local(async move {
                let result = auth_service::fetch_statistics(None, period, game_type).await;
                if *latest.borrow() != ticket {
                    return;
                }
                statistics.set(match result {
                    Ok(found) => Remote::Ready(found),
                    Err(error) => {
                        let named = statistics_refusal(crate::services::api::error_code(&error).as_deref(), crate::services::api::error_field(&error).as_deref());
                        match named {
                            Some((control, text)) => {
                                refused.set(control);
                                Remote::Failed(text)
                            }
                            None => Remote::Failed(describe(&error)),
                        }
                    }
                });
            });
        });
    }

    let select = |id: &'static str, label: &'static str, options: &'static [(&'static str, &'static str)], state: UseStateHandle<&'static str>| {
        let current = *state;
        let on_change = Callback::from(move |event: Event| {
            let chosen = event.target_unchecked_into::<web_sys::HtmlSelectElement>().value();
            if let Some((value, _)) = options.iter().find(|(value, _)| *value == chosen) {
                state.set(value);
            }
        });
        html! {
            <label class="stats-filter" for={id}>
                <span>{label}</span>
                <select id={id} class={classes!("form-input", (*refused == Some(id)).then_some("error"))}
                    aria-invalid={(*refused == Some(id)).then_some("true")} onchange={on_change}>
                    { for options.iter().map(|(value, text)| html! {
                        <option value={*value} selected={*value == current}>{*text}</option>
                    }) }
                </select>
            </label>
        }
    };
    let everything = *period == STATISTICS_PERIODS[0].0 && *game_type == STATISTICS_GAME_TYPES[0].0;

    html! {
        <section class="profile-card profile-card-wide" aria-labelledby="statistics-title">
            <div class="stats-header">
                <h2 id="statistics-title">{"Statistics"}</h2>
                <div class="stats-filters">
                    { select("stats-period", "Period", &STATISTICS_PERIODS, period.clone()) }
                    { select("stats-game-type", "Games", &STATISTICS_GAME_TYPES, game_type.clone()) }
                </div>
            </div>
            <div aria-live="polite">
            { match &*statistics {
                Remote::Loading => html! { <p class="profile-muted" role="status">{"Loading statistics…"}</p> },
                Remote::Ready(Statistics::Recorded(rows)) => html! {
                    <>
                        <dl class="stats-grid">
                            { for rows.iter().filter(|(label, _)| !matches!(label.to_lowercase().as_str(), "game type" | "period")).map(|(label, value)| html! {
                                <div class="stat"><dt>{label}</dt><dd>{value}</dd></div>
                            }) }
                        </dl>
                        <p class="profile-muted stats-note">
                            {"Win rate is net big blinds won per 100 hands. Net winnings count chips won and lost in hands; tournament prizes are payouts when an event ends and are not part of the winnings figure. Periods follow the UTC calendar."}
                        </p>
                    </>
                },
                Remote::Ready(Statistics::None) if everything => html! {
                    <p class="profile-muted">{"No statistics yet. The server has not recorded any hands for this account."}</p>
                },
                Remote::Ready(Statistics::None) => html! {
                    <p class="profile-muted">{"Nothing recorded for this period and game type."}</p>
                },
                Remote::Ready(Statistics::Unreadable) => html! {
                    <p class="profile-muted">{"Statistics are not available from the server at the moment."}</p>
                },
                Remote::Ready(Statistics::Unsupported) => html! {
                    <p class="profile-muted">{"This server does not keep player statistics."}</p>
                },
                Remote::Failed(error) => html! {
                    <p class="profile-muted" id="stats-failed" role="alert">{format!("Statistics could not be loaded: {}", error)}</p>
                },
            } }
            </div>
            <p class="stats-links">
                <Link<AppRoute> to={AppRoute::Statistics} classes="stats-advanced-link">{"See detailed statistics"}</Link<AppRoute>>
                {" (positions, streets and a trend) · "}
                <Link<AppRoute> to={AppRoute::Hands}>{"View my hand history"}</Link<AppRoute>>
            </p>
        </section>
    }
}

#[derive(Properties, PartialEq)]
struct PublicProfileFormProps {
    profile: ServerProfile,
    /// The profile as the server now has it (`None`: no profile service).
    on_saved: Callback<Option<ServerProfile>>,
}

/// Display name, bio, country, avatar address and visibility, stored by the
/// profile service.
#[function_component(PublicProfileForm)]
fn public_profile_form(props: &PublicProfileFormProps) -> Html {
    let stored_country = props.profile.country_code.clone().unwrap_or_default();
    let stored_avatar = props.profile.avatar_url.clone().unwrap_or_default();
    let name = use_state(|| props.profile.display_name.clone());
    let bio = use_state(|| props.profile.bio.clone());
    let country = use_state(|| stored_country.clone());
    let avatar = use_state(|| stored_avatar.clone());
    let is_public = use_state(|| props.profile.is_public);
    let errors = use_state(std::collections::HashMap::<&'static str, String>::new);
    let status = use_state(|| Saved::Idle);
    let confirm_remove = use_state(|| false);
    let focus = use_focus_request();

    {
        let (name, bio, is_public) = (name.clone(), bio.clone(), is_public.clone());
        let (country, avatar) = (country.clone(), avatar.clone());
        use_effect_with(props.profile.clone(), move |stored| {
            name.set(stored.display_name.clone());
            bio.set(stored.bio.clone());
            is_public.set(stored.is_public);
            country.set(stored.country_code.clone().unwrap_or_default());
            avatar.set(stored.avatar_url.clone().unwrap_or_default());
        });
    }

    let saving = *status == Saved::Saving;
    let name_changed = name.trim() != props.profile.display_name;
    let bio_changed = bio.trim() != props.profile.bio;
    let public_changed = *is_public != props.profile.is_public;
    let country_changed = country.trim().to_uppercase() != stored_country;
    let avatar_changed = avatar.trim() != stored_avatar;
    let changed = name_changed || bio_changed || public_changed || country_changed || avatar_changed;
    let bio_length = bio.chars().count();

    let text_input = |field: UseStateHandle<String>, key: &'static str| {
        let (errors, status) = (errors.clone(), status.clone());
        Callback::from(move |value: String| {
            field.set(value);
            if errors.contains_key(key) {
                let mut remaining = (*errors).clone();
                remaining.remove(key);
                errors.set(remaining);
            }
            status.set(Saved::Idle);
        })
    };
    let on_bio = {
        let (bio, status) = (bio.clone(), status.clone());
        Callback::from(move |event: InputEvent| {
            let area: web_sys::HtmlTextAreaElement = event.target_unchecked_into();
            bio.set(area.value());
            status.set(Saved::Idle);
        })
    };
    let on_public = {
        let (is_public, status) = (is_public.clone(), status.clone());
        Callback::from(move |event: Event| {
            let input: web_sys::HtmlInputElement = event.target_unchecked_into();
            is_public.set(input.checked());
            status.set(Saved::Idle);
        })
    };
    let on_submit = {
        let (name, bio, is_public) = (name.clone(), bio.clone(), is_public.clone());
        let (country, avatar) = (country.clone(), avatar.clone());
        let (errors, status, focus) = (errors.clone(), status.clone(), focus.clone());
        let on_saved = props.on_saved.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if saving || !changed {
                return;
            }
            let mut found = std::collections::HashMap::new();
            if name_changed {
                if let Err(message) = validation::validate_profile_display_name(&name) {
                    found.insert("profile-display-name", message);
                }
            }
            if country_changed {
                // Empty is allowed: it removes the country.
                if let Err(message) = validation::validate_country_code(&country) {
                    found.insert("profile-country", message);
                }
            }
            if avatar_changed {
                // Empty is allowed: it removes the picture.
                if let Err(message) = validation::validate_avatar_url(&avatar) {
                    found.insert("profile-avatar", message);
                }
            }
            if !found.is_empty() {
                let first = ["profile-display-name", "profile-country", "profile-avatar"]
                    .into_iter()
                    .find(|id| found.contains_key(id));
                errors.set(found);
                focus.set((focus.0.wrapping_add(1), first));
                return;
            }
            let change = ProfileChange {
                display_name: name_changed.then(|| (*name).clone()),
                bio: bio_changed.then(|| (*bio).clone()),
                is_public: public_changed.then_some(*is_public),
                country_code: country_changed.then(|| (*country).clone()),
                avatar_url: avatar_changed.then(|| (*avatar).clone()),
            };
            status.set(Saved::Saving);
            let (status, on_saved) = (status.clone(), on_saved.clone());
            let (errors, focus) = (errors.clone(), focus.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match auth_service::update_server_profile(&change).await {
                    Ok(saved) => {
                        on_saved.emit(Some(saved));
                        status.set(Saved::Done("Saved.".to_string()));
                    }
                    // The message carries the server's per-field reasons.
                    Err(PokerError::GameError(message)) if message.starts_with("Invalid profile data") => {
                        // Put each reason under its field; anything that
                        // belongs to no field here stays in the status line.
                        let by_field = profile_field_errors(&message);
                        if let Some((first, _)) = by_field.first() {
                            let first = *first;
                            errors.set(by_field.into_iter().collect());
                            focus.set((focus.0.wrapping_add(1), Some(first)));
                            status.set(Saved::Failed("The server did not accept these details. Nothing was saved.".to_string()));
                            return;
                        }
                        status.set(Saved::Failed(message.replacen(
                            "Invalid profile data",
                            "The server did not accept these details",
                            1,
                        )));
                    }
                    Err(error) => status.set(Saved::Failed(describe(&error))),
                }
            });
        })
    };
    let on_remove = {
        let (confirm_remove, status) = (confirm_remove.clone(), status.clone());
        let on_saved = props.on_saved.clone();
        Callback::from(move |_: MouseEvent| {
            if !*confirm_remove {
                confirm_remove.set(true);
                return;
            }
            confirm_remove.set(false);
            status.set(Saved::Saving);
            let (status, on_saved) = (status.clone(), on_saved.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match auth_service::delete_server_profile().await {
                    Ok(fresh) => {
                        on_saved.emit(fresh);
                        status.set(Saved::Done("Public profile removed. Your account and chips are unchanged.".to_string()));
                    }
                    Err(error) => status.set(Saved::Failed(describe(&error))),
                }
            });
        })
    };
    let on_keep = {
        let confirm_remove = confirm_remove.clone();
        Callback::from(move |_: MouseEvent| confirm_remove.set(false))
    };

    html! {
        <section class="profile-card" aria-labelledby="public-profile-title">
            <h2 id="public-profile-title">{"Public profile"}</h2>
            <form class="profile-form" onsubmit={on_submit} novalidate=true>
                <FormField
                    id="profile-display-name"
                    label="Display name"
                    autocomplete="nickname"
                    hint={format!(
                        "{}-{} characters: letters, numbers, spaces, _ and -. Shown on your profile and at the top of the page; at the table players see your username.",
                        validation::USERNAME_MIN, validation::USERNAME_MAX
                    )}
                    maxlength={validation::USERNAME_MAX}
                    value={(*name).clone()}
                    on_input={text_input(name.clone(), "profile-display-name")}
                    error={errors.get("profile-display-name").cloned()}
                    disabled={saving}
                />
                <div class="form-group">
                    <label for="profile-bio" class="form-label">
                        {"Bio"}<span class="form-optional">{" (optional)"}</span>
                    </label>
                    <textarea
                        id="profile-bio"
                        class="form-input form-textarea"
                        rows="3"
                        maxlength={validation::BIO_MAX.to_string()}
                        value={(*bio).clone()}
                        oninput={on_bio}
                        disabled={saving}
                        aria-describedby="profile-bio-hint"
                    />
                    <p class="field-hint" id="profile-bio-hint">{format!("{} of {} characters", bio_length, validation::BIO_MAX)}</p>
                </div>
                <FormField
                    id="profile-country"
                    label="Country"
                    optional=true
                    autocomplete="country"
                    placeholder="US"
                    hint={match validation::country_name(country.trim()) {
                        Some(name) => format!("{}. Leave empty to show no country.", name),
                        None => "Two-letter ISO country code, such as US, GB or DE. Leave empty to show no country.".to_string(),
                    }}
                    maxlength={2usize}
                    value={(*country).clone()}
                    on_input={text_input(country.clone(), "profile-country")}
                    error={errors.get("profile-country").cloned()}
                    disabled={saving}
                />
                <FormField
                    id="profile-avatar"
                    label="Avatar address"
                    optional=true
                    input_type="url"
                    autocomplete="off"
                    placeholder="https://"
                    hint={"Web address of a picture (https:// or http://). Uploading a file is not possible. Leave empty to show your initial instead.".to_string()}
                    value={(*avatar).clone()}
                    on_input={text_input(avatar.clone(), "profile-avatar")}
                    error={errors.get("profile-avatar").cloned()}
                    disabled={saving}
                />
                <label class="checkbox-label" for="profile-public">
                    <input type="checkbox" id="profile-public" checked={*is_public} onchange={on_public} disabled={saving} />
                    <span class="checkbox-text">{"Let other players view this profile"}</span>
                </label>
                <button type="submit" class="btn btn-primary" disabled={saving || !changed}>
                    { if saving { "Saving…" } else { "Save profile" } }
                </button>
                { status_line(&status) }
                <div class="profile-remove">
                    if *confirm_remove {
                        <p class="profile-muted" role="alert">
                            {"Remove your public profile? The display name goes back to your username, and the bio, country and avatar are deleted. Your account, chips and history stay."}
                        </p>
                        <div class="chips-actions">
                            <button type="button" class="btn btn-danger" id="profile-remove-confirm" onclick={on_remove} disabled={saving}>{"Yes, remove it"}</button>
                            <button type="button" class="btn btn-secondary" onclick={on_keep} disabled={saving}>{"Keep it"}</button>
                        </div>
                    } else {
                        <button type="button" class="btn-link" id="profile-remove" onclick={on_remove} disabled={saving}>{"Remove public profile"}</button>
                    }
                </div>
            </form>
        </section>
    }
}

#[function_component(SignOutButton)]
fn sign_out_button() -> Html {
    let navigator = use_navigator();
    let busy = use_state(|| false);
    let onclick = {
        let busy = busy.clone();
        Callback::from(move |_| {
            if *busy {
                return;
            }
            busy.set(true);
            let navigator = navigator.clone();
            wasm_bindgen_futures::spawn_local(async move {
                auth_service::logout().await;
                if let Some(navigator) = navigator {
                    navigator.push(&AppRoute::Home);
                }
            });
        })
    };
    html! {
        <button type="button" class="btn btn-danger" {onclick} disabled={*busy}>
            { if *busy { "Signing out…" } else { "Sign out" } }
        </button>
    }
}

#[derive(Properties, PartialEq)]
struct UserFormProps {
    user: User,
    on_saved: Callback<User>,
}

fn status_line(status: &Saved) -> Html {
    match status {
        Saved::Done(message) => html! { <p class="form-status success" role="status">{message}</p> },
        Saved::Failed(message) => html! { <p class="form-status failure" role="alert">{message}</p> },
        _ => html! {},
    }
}

/// Username and email, the two fields the backend stores.
#[function_component(AccountForm)]
fn account_form(props: &UserFormProps) -> Html {
    let username = use_state(|| props.user.username.clone());
    let email = use_state(|| props.user.email.clone());
    let username_error = use_state(|| None::<String>);
    let email_error = use_state(|| None::<String>);
    let status = use_state(|| Saved::Idle);
    let focus = use_focus_request();

    // Follow the stored account when it changes underneath the form
    // (first load, refresh), unless the user is in the middle of an edit.
    {
        let (username, email) = (username.clone(), email.clone());
        use_effect_with(
            (props.user.username.clone(), props.user.email.clone()),
            move |(stored_username, stored_email)| {
                username.set(stored_username.clone());
                email.set(stored_email.clone());
            },
        );
    }

    let new_username = username.trim().to_string();
    let new_email = email.trim().to_string();
    let username_changed = new_username != props.user.username;
    let email_changed = new_email != props.user.email;
    let saving = *status == Saved::Saving;

    let on_username = {
        let (username, username_error, status) = (username.clone(), username_error.clone(), status.clone());
        Callback::from(move |value: String| {
            username.set(value);
            username_error.set(None);
            status.set(Saved::Idle);
        })
    };
    let on_email = {
        let (email, email_error, status) = (email.clone(), email_error.clone(), status.clone());
        Callback::from(move |value: String| {
            email.set(value);
            email_error.set(None);
            status.set(Saved::Idle);
        })
    };

    let on_submit = {
        let (username_error, email_error, status, focus) =
            (username_error.clone(), email_error.clone(), status.clone(), focus.clone());
        let on_saved = props.on_saved.clone();
        let (new_username, new_email) = (new_username.clone(), new_email.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if saving || !(username_changed || email_changed) {
                return;
            }
            let username_check = if username_changed {
                validation::validate_username(&new_username)
            } else {
                Ok(())
            };
            let email_check = if email_changed {
                validation::validate_email(&new_email)
            } else {
                Ok(())
            };
            username_error.set(username_check.clone().err());
            email_error.set(email_check.clone().err());
            if username_check.is_err() {
                focus.set((focus.0.wrapping_add(1), Some("profile-username")));
                return;
            }
            if email_check.is_err() {
                focus.set((focus.0.wrapping_add(1), Some("profile-email")));
                return;
            }

            status.set(Saved::Saving);
            let (status, on_saved) = (status.clone(), on_saved.clone());
            let (new_username, new_email) = (new_username.clone(), new_email.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = auth_service::update_profile(
                    username_changed.then_some(new_username.as_str()),
                    email_changed.then_some(new_email.as_str()),
                )
                .await;
                match result {
                    Ok(saved) => {
                        let message = if username_changed {
                            format!(
                                "Saved. Sign in as \"{}\" from now on; tables show the new name after your next sign-in.",
                                saved.username
                            )
                        } else {
                            "Saved.".to_string()
                        };
                        on_saved.emit(saved);
                        status.set(Saved::Done(message));
                    }
                    Err(PokerError::GameError(message)) if message.contains("Failed to update profile") => {
                        // The backend answers 500 without a reason; a clash
                        // with another account is the usual cause.
                        status.set(Saved::Failed(
                            "The server could not save these details. That username or email may already belong to another account.".to_string(),
                        ));
                    }
                    Err(error) => status.set(Saved::Failed(describe(&error))),
                }
            });
        })
    };

    html! {
        <section class="profile-card" aria-labelledby="account-title">
            <h2 id="account-title">{"Account"}</h2>
            <form class="profile-form" onsubmit={on_submit} novalidate=true>
                <FormField
                    id="profile-username"
                    label="Username"
                    autocomplete="username"
                    hint={format!(
                        "{}-{} characters: letters, numbers, _ and -. You sign in with it and other players see it.",
                        validation::USERNAME_MIN, validation::USERNAME_MAX
                    )}
                    maxlength={validation::USERNAME_MAX}
                    value={(*username).clone()}
                    on_input={on_username}
                    error={(*username_error).clone()}
                    disabled={saving}
                    required=true
                />
                <FormField
                    id="profile-email"
                    label="Email"
                    input_type="email"
                    autocomplete="email"
                    value={(*email).clone()}
                    on_input={on_email}
                    error={(*email_error).clone()}
                    disabled={saving}
                    required=true
                />
                <button type="submit" class="btn btn-primary" disabled={saving || !(username_changed || email_changed)}>
                    { if saving { "Saving…" } else { "Save changes" } }
                </button>
                { status_line(&status) }
            </form>
        </section>
    }
}

/// The display name lives in this browser only.
#[function_component(DisplayNameForm)]
fn display_name_form(props: &UserFormProps) -> Html {
    let name = use_state(|| props.user.display_name.clone());
    let error = use_state(|| None::<String>);
    let status = use_state(|| Saved::Idle);

    {
        let name = name.clone();
        use_effect_with(props.user.display_name.clone(), move |stored| name.set(stored.clone()));
    }

    let changed = name.trim() != props.user.display_name;
    let on_input = {
        let (name, error, status) = (name.clone(), error.clone(), status.clone());
        Callback::from(move |value: String| {
            name.set(value);
            error.set(None);
            status.set(Saved::Idle);
        })
    };
    let on_submit = {
        let (name, error, status) = (name.clone(), error.clone(), status.clone());
        let on_saved = props.on_saved.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if let Err(message) = validation::validate_display_name(&name) {
                error.set(Some(message));
                return;
            }
            match auth_service::set_display_name(&name) {
                Some(saved) => {
                    let message = if saved.display_name == saved.username {
                        "Saved. Your username is shown.".to_string()
                    } else {
                        "Saved in this browser.".to_string()
                    };
                    on_saved.emit(saved);
                    status.set(Saved::Done(message));
                }
                None => status.set(Saved::Failed("Your session has ended. Please sign in again.".to_string())),
            }
        })
    };

    html! {
        <section class="profile-card" aria-labelledby="display-name-title">
            <h2 id="display-name-title">{"Display name"}</h2>
            <form class="profile-form" onsubmit={on_submit} novalidate=true>
                <FormField
                    id="profile-display-name"
                    label="Display name"
                    autocomplete="nickname"
                    hint={"Shown at the top of the page in this browser only. Other players see your username. Leave empty to use your username.".to_string()}
                    value={(*name).clone()}
                    on_input={on_input}
                    error={(*error).clone()}
                />
                <button type="submit" class="btn btn-primary" disabled={!changed}>{"Save display name"}</button>
                { status_line(&status) }
            </form>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_statistics_filter_is_named() {
        assert_eq!(statistics_refusal(Some("INVALID_QUERY"), Some("period")).map(|named| named.0), Some(Some("stats-period")));
        assert_eq!(statistics_refusal(Some("INVALID_QUERY"), Some("gameType")).map(|named| named.0), Some(Some("stats-game-type")));
        let other = statistics_refusal(Some("INVALID_QUERY"), Some("endDate")).expect("named");
        assert_eq!(other.0, None);
        assert!(other.1.contains("\u{201c}endDate\u{201d}"));
        assert!(statistics_refusal(Some("INVALID_QUERY"), None).is_some());
        assert_eq!(statistics_refusal(Some("RATE_LIMIT_EXCEEDED"), Some("period")), None);
        assert_eq!(statistics_refusal(None, None), None);
    }

    #[test]
    fn server_refusals_land_on_their_fields() {
        let message = "Invalid profile data (countryCode: Country code must be a valid ISO 3166-1 alpha-2 code; avatarUrl: Avatar must be an HTTP or HTTPS URL)";
        assert_eq!(
            profile_field_errors(message),
            vec![
                ("profile-country", "Country code must be a valid ISO 3166-1 alpha-2 code".to_string()),
                ("profile-avatar", "Avatar must be an HTTP or HTTPS URL".to_string()),
            ]
        );
        assert!(profile_field_errors("Invalid profile data").is_empty());
        assert!(profile_field_errors("Invalid profile data (bio: too long)").is_empty());
    }

    #[test]
    fn chip_errors_use_the_standard_envelope_messages() {
        let limit = PokerError::GameError("Daily deposit limit exceeded".to_string());
        assert!(chips_failure(&limit, true).contains("daily deposit limit of 50,000"));
        assert!(chips_failure(&limit, true).ends_with("come back tomorrow."));
        // With the server's numbers: its limit and how long until midnight UTC.
        let text = deposit_limit_text(Some(40_000), Some(11.0 * 3_600_000.0 + 60_000.0));
        assert!(text.contains("limit of 40,000 chips") && text.contains("in about 11 hours (midnight UTC)"), "{text}");
        assert!(deposit_limit_text(Some(50_000), Some(90_000.0)).contains("in about 2 minutes"));
        assert!(deposit_limit_text(None, Some(1.0)).contains("in about 1 minute "));
        let replay = PokerError::GameError("Idempotency key already used".to_string());
        assert!(chips_failure(&replay, true).contains("nothing was changed"));
    }
}
