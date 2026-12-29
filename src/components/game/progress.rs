// The player's own progression at the table (levels and badges).
//
// Experience and badges are decoration: they are never shown as chips,
// value or standing. The server credits a cash hand to everyone dealt into
// it when the hand is recorded, and a tournament to its entrants when the
// event completes; a spectator earns nothing, so a spectator's page asks
// nothing and shows nothing.
//
// Reading is shared with the rest of the app (`progression_service`):
// after a completed cash hand we took part in, and once when a tournament
// we entered completes, `announce()` says "progress may have changed" and
// the listener here reads it: at most one read from this page per
// completed hand. A `primo-progress` event that arrives first (the shell
// engineer fires one for a `progression` inbox item) uses up that one read
// instead. What is new is found by comparing with what was known before
// (level and earned badge ids), never from a time stamp.
use std::collections::BTreeSet;

use yew::prelude::*;
use yew_router::prelude::*;

use super::{now, GameMsg, GamePage};
use crate::components::progression::BadgeChip;
use crate::services::progression_service::{self, Achievement, Progression};
use crate::types::AppRoute;

/// The server records a hand a moment after announcing it.
const READ_DELAY_MS: f64 = 3_000.0;
/// How long the moment stays before it removes itself.
const MOMENT_MS: f64 = 12_000.0;
/// Badges drawn in the moment; any others are named in the play-by-play.
const MOMENT_BADGES: usize = 3;

/// What changed between two readings.
#[derive(Clone, Debug, PartialEq, Default)]
pub(super) struct Gain {
    /// The new level, when it went up.
    pub level: Option<u64>,
    /// Badges earned since, in catalog order.
    pub badges: Vec<Achievement>,
}

impl Gain {
    pub(super) fn is_empty(&self) -> bool {
        self.level.is_none() && self.badges.is_empty()
    }

    /// One line per item for the play-by-play.
    pub(super) fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(level) = self.level {
            lines.push(format!("You reached level {}", level));
        }
        for badge in &self.badges {
            lines.push(format!("Badge earned: {}", badge_name(badge)));
        }
        lines
    }
}

fn badge_name(badge: &Achievement) -> String {
    if badge.name.trim().is_empty() {
        badge.id.clone()
    } else {
        badge.name.clone()
    }
}

/// What was known at the last reading: the level and the earned badge ids.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Known {
    level: u64,
    earned: BTreeSet<String>,
}

impl Known {
    pub(super) fn of(progression: &Progression) -> Self {
        Self {
            level: progression.level,
            earned: progression.achievements.iter().filter(|a| a.unlocked).map(|a| a.id.clone()).collect(),
        }
    }

    /// What `progression` has that was not known. Earned is read from
    /// `unlocked` alone; a level that did not rise is not news.
    pub(super) fn gain(&self, progression: &Progression) -> Gain {
        Gain {
            level: (progression.level > self.level).then_some(progression.level),
            badges: progression
                .achievements
                .iter()
                .filter(|a| a.unlocked && !self.earned.contains(&a.id))
                .cloned()
                .collect(),
        }
    }
}

#[derive(Default)]
pub(super) struct Progress {
    /// Known before the play at this table changed anything.
    known: Option<Known>,
    /// The first reading has been asked for.
    asked: bool,
    /// A finished hand (or event) has not been read yet: one read is owed.
    owed: bool,
    /// When to say "progress may have changed" for the owed read.
    due_at: Option<f64>,
    /// The completed tournament has been counted.
    event_counted: bool,
    /// The level-up or badge being shown, and since when.
    moment: Option<(Gain, f64)>,
}

impl GamePage {
    /// Whether progress can be earned at this page: seated at a cash table,
    /// or an entrant of the tournament. Never while only watching.
    fn earns_progress(&self) -> bool {
        if self.is_tournament() {
            let my_id = self.my_id();
            self.event().map_or(false, |event| event.is_entrant(&my_id))
        } else {
            self.me().is_some() || !self.hole_cards.is_empty()
        }
    }

    /// A cash hand we were dealt into has been announced as over.
    pub(super) fn progress_hand_done(&mut self) {
        if self.is_tournament() || self.hole_cards.is_empty() || self.tourney.watch.is_some() {
            return;
        }
        self.progress.owed = true;
        self.progress.due_at = Some(now() + READ_DELAY_MS);
    }

    /// The tournament has completed (finishes are recorded then, not when
    /// a player goes out).
    pub(super) fn progress_event_done(&mut self) {
        if self.progress.event_counted || !self.earns_progress() {
            return;
        }
        self.progress.event_counted = true;
        self.progress.owed = true;
        self.progress.due_at = Some(now() + READ_DELAY_MS);
    }

    /// Once a second: the first reading, the owed announcement, and the end
    /// of the moment. Returns whether the view changed.
    pub(super) fn progress_tick(&mut self, ctx: &Context<Self>) -> bool {
        let now = now();
        if !self.progress.asked && self.earns_progress() {
            // What is known before anything is earned here.
            self.progress.asked = true;
            self.read_progress(ctx);
        }
        if self.progress.due_at.map_or(false, |at| now >= at) {
            self.progress.due_at = None;
            if self.progress.owed {
                // Our listener answers this with the one read.
                progression_service::announce();
            }
        }
        // Another part of the app may have read it since: no request.
        if let (Some(known), Some(latest)) = (&self.progress.known, progression_service::latest()) {
            let gain = known.gain(&latest);
            if !gain.is_empty() && self.earns_progress() {
                self.progress.known = Some(Known::of(&latest));
                self.show_gain(gain);
                return true;
            }
        }
        if self.progress.moment.as_ref().map_or(false, |(_, since)| now - since > MOMENT_MS) {
            self.progress.moment = None;
            return true;
        }
        false
    }

    /// `primo-progress` on the window: ours, or the app shell's for a
    /// `progression` inbox item.
    pub(super) fn progress_changed(&mut self, ctx: &Context<Self>) {
        if !self.progress.owed || !self.earns_progress() {
            return;
        }
        self.progress.owed = false;
        self.progress.due_at = None;
        self.read_progress(ctx);
    }

    fn read_progress(&self, ctx: &Context<Self>) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(progression) = progression_service::my_progression().await {
                link.send_message(GameMsg::ProgressRead(Box::new(progression)));
            }
        });
    }

    pub(super) fn progress_read(&mut self, progression: Progression) -> bool {
        let Some(known) = &self.progress.known else {
            self.progress.known = Some(Known::of(&progression));
            return false;
        };
        let gain = known.gain(&progression);
        self.progress.known = Some(Known::of(&progression));
        if gain.is_empty() || !self.earns_progress() {
            return false;
        }
        self.show_gain(gain);
        true
    }

    fn show_gain(&mut self, gain: Gain) {
        let lines = gain.lines();
        self.announce = format!("{}.", lines.join(". "));
        for line in lines {
            self.system(line);
        }
        self.progress.moment = Some((gain, now()));
    }

    /// The moment itself: a small strip at the top of the hand history,
    /// away from the cards, the pot and the action bar. It leaves by
    /// itself; the link is held back while it is our turn to act.
    pub(super) fn view_progress_moment(&self) -> Html {
        let Some((gain, _)) = &self.progress.moment else {
            return html! {};
        };
        html! {
            <div class="pp-progress-moment" role="status" data-testid="progress-moment">
                if let Some(level) = gain.level {
                    <span class="pp-progress-level">{ format!("Level {}", level) }</span>
                }
                if !gain.badges.is_empty() {
                    <span class="pp-progress-badge">
                        <span class="pp-progress-label">
                            { if gain.badges.len() == 1 { "Badge earned:" } else { "Badges earned:" } }
                        </span>
                        { for gain.badges.iter().take(MOMENT_BADGES).map(|badge| html! {
                            <BadgeChip
                                id={badge.id.clone()}
                                name={badge.name.clone()}
                                rarity={badge.rarity.clone()}
                                description={Some(badge.description.clone()).filter(|text| !text.trim().is_empty())}
                            />
                        }) }
                        if gain.badges.len() > MOMENT_BADGES {
                            // The rest are named in the play-by-play below.
                            <span class="pp-progress-label">{ format!("and {} more", gain.badges.len() - MOMENT_BADGES) }</span>
                        }
                    </span>
                }
                if !self.is_my_turn() {
                    <Link<AppRoute> to={AppRoute::Progress} classes="pp-progress-link">{"Your progress"}</Link<AppRoute>>
                }
            </div>
        }
    }

    /// The quiet links in a finished tournament's result. The statistics
    /// page reports tournament play in playing chips, apart from prizes.
    pub(super) fn view_progress_link(&self) -> Html {
        html! {
            <>
                <Link<AppRoute> to={AppRoute::Progress} classes="pp-tourney-progress">{"See your progress"}</Link<AppRoute>>
                {" · "}
                <Link<AppRoute> to={AppRoute::Statistics} classes="pp-tourney-progress pp-tourney-statistics">{"Your statistics"}</Link<AppRoute>>
            </>
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reading(level: u64, earned: &[(&str, Option<f64>)]) -> Progression {
        let entry = |id: &str, unlocked: bool, at: Option<f64>| {
            json!({"id": id, "name": format!("Name of {}", id), "description": "d", "rarity": "common", "metric": "cashHands",
                "target": 1, "current": 1, "remaining": 0, "unlocked": unlocked, "unlockedAt": at, "imported": unlocked && at.is_none()})
        };
        let mut achievements: Vec<serde_json::Value> = earned.iter().map(|(id, at)| entry(id, true, *at)).collect();
        // A locked entry that carries a time must not count as earned.
        achievements.push(entry("locked-with-time", false, Some(1.0)));
        serde_json::from_value(json!({
            "version": 1, "level": level, "xp": 0, "levelStartXp": 0, "nextLevelXp": 100, "xpToNextLevel": 100,
            "totals": {"cashHands": 0, "cashWins": 0, "tournamentsPlayed": 0, "tournamentsPaid": 0, "tournamentsWon": 0,
                "leagueEvents": 0, "leagueWins": 0, "seasonTitles": 0},
            "unlockedCount": earned.len(), "achievements": achievements, "milestones": []
        }))
        .expect("a progression reading")
    }

    #[test]
    fn nothing_new_is_no_moment() {
        let before = reading(1, &[("first-hand", Some(5.0))]);
        assert!(Known::of(&before).gain(&before).is_empty());
        // Experience alone, and a level that did not rise, are not news.
        assert!(Known::of(&reading(2, &[])).gain(&reading(1, &[])).is_empty());
    }

    #[test]
    fn a_level_and_badges_are_found_by_comparing_readings() {
        let before = Known::of(&reading(1, &[("first-hand", Some(5.0))]));
        let gain = before.gain(&reading(2, &[("first-hand", Some(5.0)), ("first-win", Some(9.0)), ("ten-hands", None)]));
        assert_eq!(gain.level, Some(2));
        // An imported entry (no time) is earned all the same; a locked one with a time is not.
        assert_eq!(gain.badges.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), vec!["first-win", "ten-hands"]);
        assert_eq!(
            gain.lines(),
            vec!["You reached level 2", "Badge earned: Name of first-win", "Badge earned: Name of ten-hands"]
        );
    }
}
