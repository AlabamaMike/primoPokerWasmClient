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
use crate::services::auth_service::{self, ServerProfile, Statistics, Wallet, WalletTransaction};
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
    let statistics = use_state(|| Remote::<Statistics>::Loading);
    // Bumping this reloads everything.
    let reload = use_state(|| 0u32);

    {
        let (user, profile_error) = (user.clone(), profile_error.clone());
        let (wallet, transactions) = (wallet.clone(), transactions.clone());
        let (server_profile, statistics) = (server_profile.clone(), statistics.clone());
        let player_id = user.as_ref().map(|user| user.id);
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
            if let Some(player_id) = player_id {
                wasm_bindgen_futures::spawn_local(async move {
                    statistics.set(match auth_service::fetch_statistics(&player_id).await {
                        Ok(found) => Remote::Ready(found),
                        Err(error) => Remote::Failed(describe(&error)),
                    });
                });
            }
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

    html! {
        <div class="profile-page">
            <header class="profile-header">
                <div class="profile-avatar" aria-hidden="true">{initial}</div>
                <div class="profile-identity">
                    <h1 class="profile-name">{&current.display_name}</h1>
                    <p class="profile-username">{format!("@{}", current.username)}</p>
                    <p class="profile-meta">
                        {&current.email}
                        {" · Member since "}
                        {current.created_at.format("%-d %b %Y").to_string()}
                    </p>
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
                                <p class="bankroll-amount" data-testid="bankroll">{format::money(wallet.balance as i64)}</p>
                                <dl class="profile-facts">
                                    <dt>{"At the tables"}</dt>
                                    <dd>{format::money(wallet.frozen as i64)}</dd>
                                    <dt>{"Kind"}</dt>
                                    <dd>{"Play chips"}</dd>
                                </dl>
                                <ChipsForm available={(wallet.balance - wallet.frozen).max(0.0) as i64} on_done={on_reload.clone()} />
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
                        <PublicProfileForm profile={profile.clone()} on_saved={{
                            let (server_profile, user) = (server_profile.clone(), user.clone());
                            Callback::from(move |saved: ServerProfile| {
                                server_profile.set(Remote::Ready(Some(saved)));
                                user.set(auth_service::stored_user());
                            })
                        }} />
                    },
                    // No profile service (or it failed): the browser-only name still works.
                    Remote::Ready(None) => html! { <DisplayNameForm user={current.clone()} on_saved={on_user_changed} /> },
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

                <section class="profile-card profile-card-wide" aria-labelledby="statistics-title">
                    <h2 id="statistics-title">{"Statistics"}</h2>
                    { match &*statistics {
                        Remote::Loading => html! { <p class="profile-muted" role="status">{"Loading statistics…"}</p> },
                        Remote::Ready(Statistics::Recorded(rows)) => html! {
                            <dl class="stats-grid">
                                { for rows.iter().filter(|(label, _)| !matches!(label.to_lowercase().as_str(), "game type" | "period")).map(|(label, value)| html! {
                                    <div class="stat"><dt>{label}</dt><dd>{value}</dd></div>
                                }) }
                            </dl>
                        },
                        Remote::Ready(Statistics::None) => html! {
                            <p class="profile-muted">{"No statistics yet. The server has not recorded any hands for this account."}</p>
                        },
                        Remote::Ready(Statistics::Unreadable) => html! {
                            <p class="profile-muted">{"Statistics are not available from the server at the moment."}</p>
                        },
                        Remote::Ready(Statistics::Unsupported) => html! {
                            <p class="profile-muted">{"This server does not keep player statistics."}</p>
                        },
                        Remote::Failed(error) => html! {
                            <p class="profile-muted">{format!("Statistics could not be loaded: {}", error)}</p>
                        },
                    } }
                </section>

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
                                            <th scope="col" class="amount">{"Amount"}</th>
                                            <th scope="col" class="amount">{"Balance"}</th>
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

fn transaction_row(transaction: &WalletTransaction) -> Html {
    // Newer backends sign the amount; older ones rely on the type.
    let debit = transaction.amount < 0.0 || format::is_debit(&transaction.kind);
    let amount = transaction.amount.abs().round() as i64;
    let signed = if debit {
        format!("−{}", format::money(amount))
    } else {
        format!("+{}", format::money(amount))
    };
    let after = transaction
        .balance
        .map(|balance| format::money(balance.round() as i64))
        .unwrap_or_else(|| "–".to_string());
    html! {
        <tr key={transaction.id.clone()}>
            <td>{format::timestamp(&transaction.timestamp)}</td>
            <td>{format::transaction_label(&transaction.kind)}</td>
            <td>{&transaction.description}</td>
            <td class={classes!("amount", if debit { "debit" } else { "credit" })}>{signed}</td>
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

fn chips_failure(error: &PokerError, adding: bool) -> String {
    match error {
        PokerError::GameError(message) if message.contains("Endpoint not found") => {
            "This server does not support adding or removing chips.".to_string()
        }
        PokerError::GameError(message) if message.contains("Failed to process deposit") => format!(
            "The server refused this deposit. It stops accepting deposits once about {} chips have been added or removed in a day.",
            format::chips(validation::DEPOSIT_MAX)
        ),
        PokerError::GameError(message) if message.contains("Insufficient") => {
            "You do not have that many chips available. Chips at a table cannot be removed.".to_string()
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
                disabled={busy}
            />
            <div class="chips-actions">
                <button type="submit" class="btn btn-secondary" id="chips-add" onclick={run(true)} disabled={busy}>{"Add chips"}</button>
                <button type="button" class="btn btn-secondary" id="chips-remove" onclick={run(false)} disabled={busy}>{"Remove chips"}</button>
            </div>
            { status_line(&status) }
        </form>
    }
}

#[derive(Properties, PartialEq)]
struct PublicProfileFormProps {
    profile: ServerProfile,
    on_saved: Callback<ServerProfile>,
}

/// Display name, bio and visibility, stored by the profile service.
#[function_component(PublicProfileForm)]
fn public_profile_form(props: &PublicProfileFormProps) -> Html {
    let name = use_state(|| props.profile.display_name.clone());
    let bio = use_state(|| props.profile.bio.clone());
    let is_public = use_state(|| props.profile.is_public);
    let name_error = use_state(|| None::<String>);
    let status = use_state(|| Saved::Idle);
    let focus = use_focus_request();

    {
        let (name, bio, is_public) = (name.clone(), bio.clone(), is_public.clone());
        use_effect_with(props.profile.clone(), move |stored| {
            name.set(stored.display_name.clone());
            bio.set(stored.bio.clone());
            is_public.set(stored.is_public);
        });
    }

    let saving = *status == Saved::Saving;
    let name_changed = name.trim() != props.profile.display_name;
    let bio_changed = bio.trim() != props.profile.bio;
    let public_changed = *is_public != props.profile.is_public;
    let changed = name_changed || bio_changed || public_changed;
    let bio_length = bio.chars().count();

    let on_name = {
        let (name, name_error, status) = (name.clone(), name_error.clone(), status.clone());
        Callback::from(move |value: String| {
            name.set(value);
            name_error.set(None);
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
        let (name_error, status, focus) = (name_error.clone(), status.clone(), focus.clone());
        let on_saved = props.on_saved.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if saving || !changed {
                return;
            }
            if name_changed {
                if let Err(message) = validation::validate_profile_display_name(&name) {
                    name_error.set(Some(message));
                    focus.set((focus.0.wrapping_add(1), Some("profile-display-name")));
                    return;
                }
            }
            status.set(Saved::Saving);
            let (name, bio, is_public) = ((*name).clone(), (*bio).clone(), *is_public);
            let (status, on_saved) = (status.clone(), on_saved.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = auth_service::update_server_profile(
                    name_changed.then_some(name.as_str()),
                    bio_changed.then_some(bio.as_str()),
                    public_changed.then_some(is_public),
                )
                .await;
                match result {
                    Ok(saved) => {
                        on_saved.emit(saved);
                        status.set(Saved::Done("Saved.".to_string()));
                    }
                    Err(PokerError::GameError(message)) if message.contains("Invalid profile data") => {
                        status.set(Saved::Failed(
                            "The server did not accept these details. Check the display name and the length of the bio.".to_string(),
                        ));
                    }
                    Err(error) => status.set(Saved::Failed(describe(&error))),
                }
            });
        })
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
                        "{}-{} characters: letters, numbers, _ and -. Shown on your profile and at the top of the page; at the table players see your username.",
                        validation::USERNAME_MIN, validation::USERNAME_MAX
                    )}
                    maxlength={validation::USERNAME_MAX}
                    value={(*name).clone()}
                    on_input={on_name}
                    error={(*name_error).clone()}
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
                <label class="checkbox-label" for="profile-public">
                    <input type="checkbox" id="profile-public" checked={*is_public} onchange={on_public} disabled={saving} />
                    <span class="checkbox-text">{"Let other players view this profile"}</span>
                </label>
                <button type="submit" class="btn btn-primary" disabled={saving || !changed}>
                    { if saving { "Saving…" } else { "Save profile" } }
                </button>
                { status_line(&status) }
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
