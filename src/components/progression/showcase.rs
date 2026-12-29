// The badge showcase: up to the catalog's maximum of earned badges, in the
// player's order, shown on their public profile. Used on /progress and on
// the own-profile page.
use gloo_events::EventListener;
use wasm_bindgen_futures::spawn_local;
use yew::prelude::*;
use yew_router::prelude::*;

use super::badge::{BadgeChip, BadgeRow};
use crate::services::progression_service::{
    self as progression, check_showcase, Achievement, Catalog, MyShowcase, Progression, ShowcaseRefusal,
};
use crate::types::{AppRoute, PokerError};

fn words(error: &PokerError) -> String {
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    }
}

#[derive(Clone, PartialEq)]
enum Loaded {
    Loading,
    Failed(String),
    Ready { catalog: Catalog, progress: Progression, showcase: MyShowcase },
}

#[derive(Clone, PartialEq)]
enum Status {
    Idle,
    Saving,
    Saved(String),
    /// A local check or a refusal that the player can fix here.
    Problem(String),
    /// 404 `PROFILE_NOT_FOUND`.
    NoProfile,
    /// 503: offer to try the same change again.
    Unavailable,
}

async fn read() -> Loaded {
    let catalog = match progression::catalog().await {
        Ok(catalog) => catalog,
        Err(error) => return Loaded::Failed(words(&error)),
    };
    let progress = match progression::my_progression().await {
        Ok(progress) => progress,
        Err(error) if progression::is_unavailable(&error) => {
            return Loaded::Failed("Progress is temporarily unavailable.".to_string())
        }
        Err(error) => return Loaded::Failed(words(&error)),
    };
    match progression::my_showcase().await {
        Ok(showcase) => Loaded::Ready { catalog, progress, showcase },
        Err(error) => Loaded::Failed(words(&error)),
    }
}

/// The entry for an id: the player's own entry, else the catalog's, else a
/// stand-in that only carries the id (a badge a newer server removed).
fn entry(id: &str, progress: &Progression, catalog: &Catalog) -> Achievement {
    progress
        .badge(id)
        .or_else(|| catalog.badge(id))
        .cloned()
        .unwrap_or_else(|| Achievement { id: id.to_string(), name: id.to_string(), ..Achievement::default() })
}

#[derive(Properties, PartialEq)]
pub struct ShowcaseProps {
    /// Change to read everything again (the profile was saved or removed).
    #[prop_or_default]
    pub refresh: u32,
    /// The card's heading level differs between the pages that use it.
    #[prop_or(AttrValue::from("pg-card"))]
    pub class: AttrValue,
    /// Add a link to /progress (for the copy on the profile page).
    #[prop_or_default]
    pub link: bool,
}

#[function_component(Showcase)]
pub fn showcase(props: &ShowcaseProps) -> Html {
    let loaded = use_state(|| Loaded::Loading);
    let draft = use_state(Vec::<String>::new);
    let status = use_state(|| Status::Idle);
    // What the draft was last set from, to keep unsaved changes through a
    // background re-read.
    let base = use_mut_ref(Vec::<String>::new);
    let dirty = use_mut_ref(|| false);

    let load = {
        let (loaded, draft) = (loaded.clone(), draft.clone());
        let (base, dirty) = (base.clone(), dirty.clone());
        Callback::from(move |_: ()| {
            let (loaded, draft) = (loaded.clone(), draft.clone());
            let (base, dirty) = (base.clone(), dirty.clone());
            spawn_local(async move {
                let answer = read().await;
                if let Loaded::Ready { showcase, .. } = &answer {
                    if !*dirty.borrow() {
                        draft.set(showcase.ids.clone());
                    }
                    *base.borrow_mut() = showcase.ids.clone();
                }
                loaded.set(answer);
            });
        })
    };

    {
        let load = load.clone();
        use_effect_with(props.refresh, move |_| {
            load.emit(());
            let window = web_sys::window().expect("window");
            let listener = EventListener::new(&window, progression::PROGRESS_EVENT, move |_| load.emit(()));
            move || drop(listener)
        });
    }

    let change = {
        let (draft, status, dirty, base) = (draft.clone(), status.clone(), dirty.clone(), base.clone());
        move |next: Vec<String>| {
            *dirty.borrow_mut() = next != *base.borrow();
            draft.set(next);
            status.set(Status::Idle);
        }
    };

    let save = {
        let (loaded, draft, status) = (loaded.clone(), draft.clone(), status.clone());
        let (base, dirty) = (base.clone(), dirty.clone());
        Callback::from(move |refresh_first: bool| {
            let Loaded::Ready { catalog, progress, showcase } = (*loaded).clone() else { return };
            let ids = (*draft).clone();
            if !refresh_first {
                if let Err(problem) = check_showcase(&ids, &progress.achievements, catalog.max_featured) {
                    status.set(Status::Problem(problem.text()));
                    return;
                }
            }
            status.set(Status::Saving);
            let (loaded, draft, status) = (loaded.clone(), draft.clone(), status.clone());
            let (base, dirty) = (base.clone(), dirty.clone());
            spawn_local(async move {
                let mut progress = progress;
                if refresh_first {
                    // After a 503 the account state is read again first.
                    progression::announce();
                    if let Ok(fresh) = progression::my_progression().await {
                        progress = fresh;
                    }
                }
                match progression::set_featured(ids.clone()).await {
                    Ok(stored) => {
                        *base.borrow_mut() = stored.clone();
                        *dirty.borrow_mut() = false;
                        draft.set(stored.clone());
                        let note = match (stored.is_empty(), showcase.is_public) {
                            (true, _) => "Showcase cleared.",
                            (false, true) => "Showcase saved. Other players see it on your public profile.",
                            // The note under the editor says who can see it.
                            (false, false) => "Showcase saved.",
                        };
                        loaded.set(Loaded::Ready {
                            catalog,
                            progress,
                            showcase: MyShowcase { ids: stored, ..showcase },
                        });
                        status.set(Status::Saved(note.to_string()));
                    }
                    Err(error) => status.set(match progression::refusal_of(&error) {
                        ShowcaseRefusal::Invalid => Status::Problem(format!(
                            "The server did not accept this selection. Choose up to {} different earned badges and try again.",
                            catalog.max_featured
                        )),
                        ShowcaseRefusal::Locked => Status::Problem(
                            "One of these badges is not earned yet. Only earned badges can be featured.".to_string(),
                        ),
                        ShowcaseRefusal::NoProfile => Status::NoProfile,
                        ShowcaseRefusal::Unavailable => Status::Unavailable,
                        ShowcaseRefusal::Other => Status::Problem(words(&error)),
                    }),
                }
            });
        })
    };

    let on_profile = props.link;
    let body = match &*loaded {
        Loaded::Loading => html! { <p class="sp-sub" role="status">{"Loading your showcase…"}</p> },
        Loaded::Failed(message) => html! {
            <div class="pg-state" role="alert">
                <p>{ format!("Your showcase could not be loaded: {}", message) }</p>
                <button type="button" class="btn btn-secondary" onclick={load.reform(|_| ())}>{"Try again"}</button>
            </div>
        },
        Loaded::Ready { catalog, progress, showcase } => {
            let max = catalog.max_featured;
            let chosen: Vec<Achievement> = draft.iter().map(|id| entry(id, progress, catalog)).collect();
            let available: Vec<Achievement> =
                progress.earned().into_iter().filter(|badge| !draft.contains(&badge.id)).collect();
            let full = draft.len() as u64 >= max;
            let saving = *status == Status::Saving;
            let unchanged = *draft == showcase.ids;
            let no_profile = !showcase.has_profile || *status == Status::NoProfile;
            let nothing_earned = progress.earned().is_empty();

            let moved = |from: usize, to: usize| {
                let (draft, change) = (draft.clone(), change.clone());
                Callback::from(move |_: MouseEvent| {
                    let mut next = (*draft).clone();
                    if from < next.len() && to < next.len() {
                        next.swap(from, to);
                        change(next);
                    }
                })
            };
            let removed = |index: usize| {
                let (draft, change) = (draft.clone(), change.clone());
                Callback::from(move |_: MouseEvent| {
                    let mut next = (*draft).clone();
                    if index < next.len() {
                        next.remove(index);
                        change(next);
                    }
                })
            };
            let added = |id: String| {
                let (draft, change) = (draft.clone(), change.clone());
                Callback::from(move |_: MouseEvent| {
                    let mut next = (*draft).clone();
                    if !next.contains(&id) {
                        next.push(id.clone());
                        change(next);
                    }
                })
            };
            let cleared = {
                let change = change.clone();
                Callback::from(move |_: MouseEvent| change(Vec::new()))
            };
            let last = chosen.len().saturating_sub(1);

            html! {
                <>
                    <p class="sp-sub">
                        { format!(
                            "Choose up to {} of the badges you have earned, in the order to show them on your public profile. Badges are decoration only.",
                            max
                        ) }
                    </p>
                    if no_profile {
                        <p class="pg-note" id="showcase-no-profile" role={ if *status == Status::NoProfile { "alert" } else { "note" } }>
                            {"Create your profile first: badges are shown on your public profile, and you have not saved one yet. "}
                            if on_profile {
                                {"Save the Public profile form on this page, then choose your badges here."}
                            } else {
                                <Link<AppRoute> to={AppRoute::Profile}>{"Go to your profile"}</Link<AppRoute>>
                            }
                        </p>
                    } else if nothing_earned && chosen.is_empty() {
                        <p class="pg-note" id="showcase-empty">{"You have not earned a badge yet. Once you do, you can feature it here."}</p>
                    } else {
                        <h3 id="showcase-chosen-title">{ format!("Featured ({} of {})", chosen.len(), max) }</h3>
                        if chosen.is_empty() {
                            <p class="pg-note" id="showcase-none">{"No badge is featured."}</p>
                        } else {
                            <ol class="pg-showcase" id="showcase-list" aria-labelledby="showcase-chosen-title">
                                { for chosen.iter().enumerate().map(|(index, badge)| html! {
                                    <li key={badge.id.clone()} data-badge={badge.id.clone()}>
                                        <span class="pg-showcase-place" aria-hidden="true">{ index + 1 }</span>
                                        <BadgeChip id={badge.id.clone()} name={badge.name.clone()} rarity={badge.rarity.clone()} description={Some(badge.description.clone())} />
                                        <span class="pg-showcase-actions">
                                            <button type="button" class="btn btn-secondary btn-sm" disabled={saving || index == 0}
                                                aria-label={format!("Move {} earlier", badge.name)} onclick={moved(index, index.saturating_sub(1))}>{"Earlier"}</button>
                                            <button type="button" class="btn btn-secondary btn-sm" disabled={saving || index == last}
                                                aria-label={format!("Move {} later", badge.name)} onclick={moved(index, (index + 1).min(last))}>{"Later"}</button>
                                            <button type="button" class="btn btn-secondary btn-sm" disabled={saving}
                                                aria-label={format!("Remove {} from the showcase", badge.name)} onclick={removed(index)}>{"Remove"}</button>
                                        </span>
                                    </li>
                                }) }
                            </ol>
                        }
                        if !available.is_empty() {
                            <h3 id="showcase-available-title">{"Earned badges you can add"}</h3>
                            <ul class="pg-available" id="showcase-available" aria-labelledby="showcase-available-title">
                                { for available.iter().map(|badge| html! {
                                    <li key={badge.id.clone()}>
                                        <BadgeChip id={badge.id.clone()} name={badge.name.clone()} rarity={badge.rarity.clone()} description={Some(badge.description.clone())} />
                                        <button type="button" class="btn btn-secondary btn-sm" disabled={saving || full} data-add={badge.id.clone()}
                                            aria-label={format!("Add {} to the showcase", badge.name)} onclick={added(badge.id.clone())}>{"Add"}</button>
                                    </li>
                                }) }
                            </ul>
                            if full {
                                <p class="pg-note" id="showcase-full">{ format!("The showcase holds {}. Remove one to add another.", max) }</p>
                            }
                        }
                        <div class="pg-actions">
                            <button type="button" class="btn btn-primary" id="showcase-save" disabled={saving || unchanged}
                                onclick={save.reform(|_| false)}>
                                { if saving { "Saving…" } else { "Save showcase" } }
                            </button>
                            <button type="button" class="btn btn-secondary" id="showcase-clear" disabled={saving || chosen.is_empty()} onclick={cleared}>
                                {"Clear all"}
                            </button>
                        </div>
                    }
                    { match &*status {
                        Status::Saved(note) => html! { <p class="form-status success" id="showcase-status" role="status">{ note }</p> },
                        Status::Problem(text) => html! { <p class="form-status failure" id="showcase-status" role="alert">{ text }</p> },
                        Status::Unavailable => html! {
                            <p class="form-status failure" id="showcase-status" role="alert">
                                {"Progress is temporarily unavailable, so the showcase was not changed. "}
                                <button type="button" class="btn btn-secondary btn-sm" id="showcase-retry" onclick={save.reform(|_| true)}>{"Try again"}</button>
                            </p>
                        },
                        Status::Idle if !unchanged && !no_profile => html! {
                            <p class="pg-note" id="showcase-status" role="status">{"Not saved yet."}</p>
                        },
                        _ => Html::default(),
                    } }
                    if !no_profile && !showcase.ids.is_empty() && !showcase.is_public {
                        <p class="pg-note" id="showcase-private">{"Your profile is private. Other players see your featured badges only while your profile is public."}</p>
                    }
                </>
            }
        }
    };

    html! {
        <section class={classes!(props.class.to_string(), "pg-showcase-card")} aria-labelledby="showcase-title" id="showcase">
            <h2 id="showcase-title">{"Badge showcase"}</h2>
            { body }
            if props.link {
                <p class="pg-note"><Link<AppRoute> to={AppRoute::Progress}>{"See your level and all badges"}</Link<AppRoute>></p>
            }
        </section>
    }
}

#[derive(Properties, PartialEq)]
pub struct MyBadgesProps {
    #[prop_or_default]
    pub refresh: u32,
}

/// The signed-in player's featured badges as others see them, read-only.
/// Renders nothing while there are none.
#[function_component(MyFeaturedBadges)]
pub fn my_featured_badges(props: &MyBadgesProps) -> Html {
    let badges = use_state(Vec::<Achievement>::new);
    {
        let badges = badges.clone();
        use_effect_with(props.refresh, move |_| {
            let load = move || {
                let badges = badges.clone();
                spawn_local(async move {
                    let (Ok(catalog), Ok(ids)) = (progression::catalog().await, progression::my_featured().await) else {
                        return;
                    };
                    badges.set(catalog.pick(&ids));
                });
            };
            load();
            let window = web_sys::window().expect("window");
            let listener = EventListener::new(&window, progression::PROGRESS_EVENT, move |_| load());
            move || drop(listener)
        });
    }
    html! { <BadgeRow badges={(*badges).clone()} /> }
}
