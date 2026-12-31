// Shared display pieces for cosmetic rewards: the frame around an avatar
// and the title shown with a name. Both resolve ids through the challenge
// catalog and fall back to the plain appearance for anything unknown: an
// id from a newer catalog, a frame whose colours are not strict hex, a
// player without a public profile, or a catalog that has not arrived yet.
//
// Either pass the worn id (`frame` / `title`) when the caller already has
// it, or a `player_id`: that goes through
// `challenge_service::equipped_of`, which reads a player's public profile
// at most once per session and never holds up rendering.
use gloo_events::EventListener;
use yew::prelude::*;

use crate::services::challenge_service::{self, Slot, COSMETICS_EVENT};
use crate::services::economy_service;
use crate::utils::validation;

/// Render again whenever something that decides how a player looks
/// arrives (the catalog, a lookup, an equip, a change of session).
#[hook]
fn use_cosmetics_watch() {
    let update = use_force_update();
    use_effect_with((), move |_| {
        let listener =
            web_sys::window().map(|window| EventListener::new(&window, COSMETICS_EVENT, move |_| update.force_update()));
        move || drop(listener)
    });
}

/// The worn id for `slot`: the given one, else the looked-up one.
fn worn(slot: Slot, given: &Option<String>, player_id: &Option<String>) -> Option<String> {
    let given = given.as_deref().map(str::trim).filter(|id| !id.is_empty());
    if let Some(id) = given {
        challenge_service::ensure_catalog();
        return Some(id.to_string());
    }
    let player_id = player_id.as_deref().map(str::trim).filter(|id| !id.is_empty())?;
    let lookup = challenge_service::equipped_of(player_id);
    match slot {
        Slot::Title => lookup.title().map(str::to_string),
        Slot::Frame => lookup.frame().map(str::to_string),
    }
}

#[derive(Properties, PartialEq)]
pub struct FramedAvatarProps {
    /// The worn frame's id, when the caller has it. Wins over `player_id`.
    #[prop_or_default]
    pub frame: Option<String>,
    /// Whose frame to look up when `frame` is not given.
    #[prop_or_default]
    pub player_id: Option<String>,
    /// The picture's address for the built-in avatar. Only http(s)
    /// addresses are loaded, without a referrer.
    #[prop_or_default]
    pub url: Option<String>,
    /// Shown by the built-in avatar when there is no picture.
    #[prop_or_default]
    pub initial: AttrValue,
    /// Extra classes for the outer element (size it with `--cz-size`).
    #[prop_or_default]
    pub class: Classes,
    /// The caller's own avatar markup. When given it is wrapped as it is
    /// and `url` / `initial` are not used.
    #[prop_or_default]
    pub children: Children,
}

/// How to draw a design: a challenge reward from the catalog, else a
/// rewards-store design (which the challenge catalog does not list). The
/// server only reports a design on a player while it is valid, so an
/// expired or refunded one never reaches this.
fn design(id: &str) -> Option<challenge_service::Cosmetic> {
    challenge_service::cosmetic(id).or_else(|| economy_service::store_cosmetic(id))
}

/// An avatar with the player's frame around it: a ring with a linear
/// gradient between the frame's two colours, named for screen readers
/// ("Ember frame"). Without a known frame it is just the avatar.
#[function_component(FramedAvatar)]
pub fn framed_avatar(props: &FramedAvatarProps) -> Html {
    use_cosmetics_watch();
    let failed = use_state(|| None::<String>);
    let frame = worn(Slot::Frame, &props.frame, &props.player_id)
        .and_then(|id| design(&id))
        .filter(|cosmetic| cosmetic.slot == Slot::Frame);
    // `frame_style` is `None` unless both colours are strict #rrggbb.
    let ring = frame.as_ref().and_then(|frame| frame.frame_style().map(|style| (frame, style)));

    let inner = if props.children.is_empty() {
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
                    <span class="cz-face has-picture">
                        <img src={address} alt="" referrerpolicy="no-referrer" loading="lazy" decoding="async"
                            data-testid="cz-picture" {onerror} />
                    </span>
                }
            }
            None => html! { <span class="cz-face" aria-hidden="true" data-testid="cz-initial">{props.initial.clone()}</span> },
        }
    } else {
        html! { <>{ for props.children.iter() }</> }
    };

    match ring {
        Some((frame, style)) => html! {
            <span class={classes!("cz-avatar", "cz-framed", economy_service::is_premium_style(&frame.id).then_some("cz-premium"), props.class.clone())}
                {style} data-frame={frame.id.clone()}>
                <span class="cz-avatar-inner">{inner}</span>
                <span class="sr-only">{frame.label()}</span>
            </span>
        },
        None => html! {
            <span class={classes!("cz-avatar", props.class.clone())}>
                <span class="cz-avatar-inner">{inner}</span>
            </span>
        },
    }
}

#[derive(Properties, PartialEq)]
pub struct TitleTextProps {
    /// The worn title's id, when the caller has it. Wins over `player_id`.
    #[prop_or_default]
    pub title: Option<String>,
    /// Whose title to look up when `title` is not given.
    #[prop_or_default]
    pub player_id: Option<String>,
    /// Extra classes for the element.
    #[prop_or_default]
    pub class: Classes,
}

/// The player's title as text (the catalog's name). Renders nothing when
/// no title is worn or the id is not a title this catalog knows.
#[function_component(TitleText)]
pub fn title_text(props: &TitleTextProps) -> Html {
    use_cosmetics_watch();
    let title = worn(Slot::Title, &props.title, &props.player_id)
        .and_then(|id| design(&id))
        .filter(|cosmetic| cosmetic.slot == Slot::Title);
    match title {
        Some(title) => html! {
            <span class={classes!("cz-title", economy_service::is_premium_style(&title.id).then_some("cz-premium"), props.class.clone())}
                data-title={title.id.clone()}>
                <span class="sr-only">{"Title: "}</span>{title.name}
            </span>
        },
        None => html! {},
    }
}
