// Rendering for the table page. All styles live in `styles/game.css`, scoped
// under `.pp-game-page`.
use web_sys::HtmlInputElement;
use yew::prelude::*;
use yew_router::prelude::*;

use super::{
    hand_rank, money, now, Away, ChatNote, ClubGone, GameMsg, GamePage, LogKind, Stage, Stand, StandReason, Wager, CHAT_MAX_LEN,
    FINISHED_GRACE_MS, MAX_REPAIR_ATTEMPTS, MAX_RESEAT_ATTEMPTS,
};
use crate::components::cosmetics::{FramedAvatar, TitleText};
use crate::components::lobby::InviteFriendsDialog;
use super::launch;
use crate::services::{api, matchmaking_service, status_service};
use crate::services::protocol::{CardDto, MuteEnd, PlayerDto};
use crate::types::AppRoute;

pub(super) fn card_face(card: &CardDto, class: &'static str) -> Html {
    let classes = classes!("pp-card", class, if card.is_red() { "red" } else { "black" });
    html! {
        <div class={classes} role="img" aria-label={card.spoken()}>
            <span class="pp-card-rank" aria-hidden="true">{&card.rank}</span>
            <span class="pp-card-suit" aria-hidden="true">{card.suit_symbol()}</span>
        </div>
    }
}

pub(super) fn card_back(class: &'static str) -> Html {
    html! { <div class={classes!("pp-card", "back", class)} aria-hidden="true"></div> }
}

fn game_name(game_type: &str) -> &'static str {
    match game_type {
        "texas_holdem" => "Texas Hold'em",
        "omaha" => "Omaha",
        "omaha_hi_lo" => "Omaha Hi-Lo",
        "7_card_stud" => "Seven-card stud",
        "7_card_stud_hi_lo" => "Seven-card stud Hi-Lo",
        _ => "Poker",
    }
}

fn structure_name(structure: &str) -> &'static str {
    match structure {
        "no_limit" => "no limit",
        "pot_limit" => "pot limit",
        "limit" | "fixed_limit" => "fixed limit",
        _ => "",
    }
}

fn clock(seconds: i64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn input_value(event: &InputEvent) -> String {
    event.target_unchecked_into::<HtmlInputElement>().value()
}

/// Where a seat sits, as percentages of the table area: (left, top) for the
/// wide table and for the tall table used on narrow screens. `offset` counts
/// seats clockwise from our own, which is always bottom centre.
pub(super) fn seat_position(offset: i64, count: i64) -> (f64, f64, f64, f64) {
    let angle = std::f64::consts::FRAC_PI_2 + offset as f64 * std::f64::consts::TAU / count as f64;
    let (sin, cos) = angle.sin_cos();
    (50.0 + 45.5 * cos, 50.0 + 42.0 * sin, 50.0 + 39.5 * cos, 50.0 + 44.0 * sin)
}

/// The new-case form of the support pages, prefilled for a report about a
/// hand and/or a player: `/support/new?kind=report&game=..&player=..&name=..`.
fn report_href(game_id: Option<&str>, player: Option<(&str, &str)>) -> String {
    let encode = |text: &str| String::from(js_sys::encode_uri_component(text));
    let mut href = "/support/new?kind=report".to_string();
    if let Some((id, name)) = player {
        href.push_str(&format!("&player={}&name={}", encode(id), encode(name)));
    }
    if let Some(game_id) = game_id {
        href.push_str(&format!("&game={}", encode(game_id)));
    }
    href
}

impl GamePage {
    pub(super) fn view_page(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        html! {
            // (`data-tournament` lets app-wide notices see that this event,
            // and so its result, is already on screen here.)
            <div class={classes!("pp-game-page", (self.stage == Stage::Live && self.is_my_turn()).then_some("acting"))}
                data-tournament={self.is_tournament().then(|| ctx.props().room_id.clone())}>
                { self.view_header(ctx) }
                if self.invite_open && self.can_invite() {
                    // The lobby's dialog: it loads the accepted friends,
                    // sends the invitations and words the refusals.
                    <InviteFriendsDialog
                        table_id={ctx.props().room_id.clone()}
                        table_name={self.config.as_ref().map(|c| c.name.clone()).unwrap_or_default()}
                        on_close={link.callback(|_| GameMsg::Invite(false))} />
                }
                if let Some(error) = &self.error {
                    <div class="pp-error" role="alert">
                        <span>{error}</span>
                        <button type="button" onclick={link.callback(|_| GameMsg::DismissError)} aria-label="Dismiss this message">{"×"}</button>
                    </div>
                }
                if let Some(text) = self.seat_deadline_text() {
                    <div class="pp-arrival pp-seat-deadline" role="status" data-testid="seat-deadline"><span>{text}</span></div>
                }
                if self.deal_changed.is_some() && self.stage == Stage::Live {
                    // Discreet: a note, not an alarm. The first receipt is kept.
                    <div class="pp-arrival pp-deal-note" role="status" data-testid="deal-changed">
                        <span><strong>{"The table sent a different deal receipt for a hand than the one first saved."}</strong>{" The first is kept. After the hand, \"Verify this deal\" on its replay compares the record with it; this alone does not show that anything improper happened."}</span>
                        <button type="button" onclick={link.callback(|_| GameMsg::DismissDeal)} aria-label="Dismiss this message">{"×"}</button>
                    </div>
                }
                if let Some(arrival) = self.arrival.as_ref().filter(|_| self.stage == Stage::Live) {
                    <div class="pp-arrival" role="status" data-testid="table-moved">
                        <span><strong>{"You were moved to a busier table."}</strong>{" "}{arrival.text()}</span>
                        <button type="button" onclick={link.callback(|_| GameMsg::DismissArrival)} aria-label="Dismiss this message">{"×"}</button>
                    </div>
                }
                {
                    match &self.stage {
                        Stage::Loading => html! { <div class="pp-notice" role="status">{"Loading table..."}</div> },
                        Stage::NotFound => html! {
                            <div class="pp-notice">
                                <h2>{"Table not found"}</h2>
                                <p>{"There is no table with this ID that you can open. If an invitation, a seat alert or a shared link brought you here, the table has been removed since, or the link is incomplete."}</p>
                                <p class="pp-club-private">{"If this is a private club game or a game of a private group: only its members can open it, and the server does not tell anyone else that it exists. Open your clubs or your groups to see the games you can join."}</p>
                                <div class="pp-notice-actions">
                                    <Link<AppRoute> to={AppRoute::Lobby} classes="pp-btn">{"Back to lobby"}</Link<AppRoute>>
                                    <Link<AppRoute> to={AppRoute::Clubs} classes="pp-btn subtle">{"Your clubs"}</Link<AppRoute>>
                                </div>
                            </div>
                        },
                        Stage::ClubGone(why) => html! {
                            <div class="pp-notice pp-club-gone" role="alert" data-community-gone={self.community.is_some().then_some("true")} data-club-gone={match why {
                                ClubGone::Revoked => "revoked",
                                ClubGone::Closed => "closed",
                                ClubGone::Unavailable => "unavailable",
                            }}>
                                { match why {
                                    ClubGone::Revoked if self.community.is_some() => html! {
                                        <>
                                            <h2>{super::community::REVOKED_TITLE}</h2>
                                            <p>{super::community::REVOKED_TEXT}</p>
                                            <p class="pp-note">{"If you had a seat at a cash table, the server cashes it out to your wallet; if you were all-in, your share is paid when the hand ends. This page does not connect to the table again."}</p>
                                        </>
                                    },
                                    ClubGone::Closed if self.community.is_some() => html! {
                                        <>
                                            <h2>{"This game has been closed"}</h2>
                                            <p>{"The game's organiser closed the table."}</p>
                                        </>
                                    },
                                    ClubGone::Unavailable if self.community.is_some() => html! {
                                        <>
                                            <h2>{"This game is no longer available"}</h2>
                                            <p>{"The table has been closed, or you are no longer a member of its group. Chips you had at a cash table are returned to your wallet by the server."}</p>
                                        </>
                                    },
                                    ClubGone::Revoked => html! {
                                        <>
                                            <h2>{"You no longer have access to this club's games"}</h2>
                                            <p>{"You are no longer an active member of the club this game belongs to, so the table has been closed for you. You are still signed in."}</p>
                                            <p class="pp-note">{"If you had a seat at a cash table, the server cashes it out to your wallet. If you were all-in, the hand is played out first and your share is paid when it ends; until then the amount shows as pending in your wallet. A tournament stack stays in the event and is blinded off."}</p>
                                        </>
                                    },
                                    ClubGone::Closed => html! {
                                        <>
                                            <h2>{"This club table has been closed"}</h2>
                                            <p>{"A club manager closed the table. Nobody was seated, so no chips were in play."}</p>
                                        </>
                                    },
                                    ClubGone::Unavailable => html! {
                                        <>
                                            <h2>{"This club game is no longer available"}</h2>
                                            <p>{"The table has been closed, or you are no longer an active member of its club. Chips you had at a cash table are returned to your wallet by the server."}</p>
                                        </>
                                    },
                                } }
                                <div class="pp-notice-actions">
                                    if self.community.is_some() {
                                        <Link<AppRoute> to={AppRoute::Community} classes="pp-btn">{"Your groups"}</Link<AppRoute>>
                                    }
                                    if let (Some(club), false) = (&self.club, *why == ClubGone::Revoked) {
                                        <Link<AppRoute> to={AppRoute::Club { id: club.id.clone() }} classes="pp-btn">{"Back to the club"}</Link<AppRoute>>
                                    }
                                    if self.community.is_none() {
                                        <Link<AppRoute> to={AppRoute::Clubs} classes={classes!("pp-btn", (*why != ClubGone::Revoked).then_some("subtle"))}>{"Your clubs"}</Link<AppRoute>>
                                    }
                                    <Link<AppRoute> to={AppRoute::Lobby} classes="pp-btn subtle">{"Lobby"}</Link<AppRoute>>
                                </div>
                            </div>
                        },
                        Stage::Failed(error) => html! {
                            <div class="pp-notice">
                                <h2>{"Could not load the table"}</h2>
                                <p>{error}</p>
                                <div class="pp-notice-actions">
                                    <button type="button" class="pp-btn" onclick={link.callback(|_| GameMsg::Reconnect)}>{"Try again"}</button>
                                    <Link<AppRoute> to={AppRoute::Lobby} classes="pp-btn subtle">{"Back to lobby"}</Link<AppRoute>>
                                </div>
                            </div>
                        },
                        Stage::Restricted => html! {
                            <div class="pp-notice pp-restricted" role="alert">
                                <h2>{"Your account has been restricted"}</h2>
                                <p>{api::ACCOUNT_RESTRICTED_NOTICE}</p>
                                <p class="pp-note">{"The server closed this table for you (\"Account restricted\"). Chips you had at a cash table follow the usual rules for a player who disconnects; a tournament seat stays in the event."}</p>
                                <div class="pp-notice-actions">
                                    <Link<AppRoute> to={AppRoute::Login} classes="pp-btn">{"Go to sign in"}</Link<AppRoute>>
                                </div>
                            </div>
                        },
                        Stage::BuyIn | Stage::Joining => self.view_buy_in(ctx),
                        Stage::Live if self.replaced => html! {
                            <div class="pp-notice pp-replaced" role="alert">
                                <h2>{"This table is open in another tab or device"}</h2>
                                <p>{"Your seat is being played from there. A player can have one connection to a table at a time, so this tab has stopped."}</p>
                                <div class="pp-notice-actions">
                                    <button type="button" class="pp-btn" onclick={link.callback(|_| GameMsg::TakeOver)}>{"Use this tab"}</button>
                                    <Link<AppRoute> to={AppRoute::Lobby} classes="pp-btn subtle">{"Back to lobby"}</Link<AppRoute>>
                                </div>
                                <p class="pp-note">{"\"Use this tab\" moves your seat here and stops the other one. Going back to the lobby leaves your seat as it is."}</p>
                            </div>
                        },
                        Stage::Live => self.view_table(ctx),
                    }
                }
                if self.confirm_leave {
                    { self.view_leave_dialog(ctx) }
                }
                if self.tourney.standings_open && self.stage == Stage::Live {
                    { self.view_standings(ctx) }
                }
                <div class="pp-sr" role="status" aria-live="polite" aria-atomic="true">{&self.announce}</div>
            </div>
        }
    }

    fn view_header(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let title = self
            .config
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Poker table".to_string());
        let live = self.stage == Stage::Live;
        let tournament = self.is_tournament();
        let over = self.event().map_or(false, |event| event.status.is_over());
        let conn = if self.replaced {
            ("off", "○ Stopped: open elsewhere")
        } else if over {
            ("on", "● Event over")
        } else if self.connected && tournament && self.me().is_none() {
            ("on", "● Connected, watching")
        } else if self.connected {
            ("on", "● Connected")
        } else if self.sat_out.is_some() && !self.rest_joining {
            ("on", "● Watching, not seated")
        } else if self.offline {
            ("off", "○ Offline: waiting for the network")
        } else {
            ("off", "○ Reconnecting...")
        };
        html! {
            <header class="pp-header">
                <div class="pp-header-main">
                    <h1 class="pp-title">{title}</h1>
                    <div class="pp-meta">
                        if let Some(config) = &self.config {
                            <span class="pp-game-kind">{format!("{}, {}", game_name(&config.game_type), structure_name(&config.betting_structure))}</span>
                            if tournament {
                                <span class="pp-game-format">{"Tournament"}</span>
                                { self.view_club_label() }
                            } else {
                                { self.view_club_label() }
                                <span>{format!("Blinds {}/{}", money(config.small_blind), money(config.big_blind))}</span>
                                <span>{format!("{} of {} seats taken", self.players.len(), config.max_players)}</span>
                                if self.can_invite() {
                                    <button type="button" class="pp-btn small subtle pp-invite"
                                        title="Send a friend a notification with a link to this table. It does not hold a seat."
                                        onclick={link.callback(|_| GameMsg::Invite(true))}>{"Invite a friend"}</button>
                                }
                            }
                        }
                        if live {
                            <span class={classes!("pp-conn", conn.0)} role="status">{conn.1}</span>
                        }
                    </div>
                </div>
                if !tournament && self.club.is_none() {
                    <div class="pp-table-id">
                        <label for="pp-table-id-field">{"Table ID (share to invite)"}</label>
                        <input id="pp-table-id-field" readonly=true value={ctx.props().room_id.clone()}
                            onclick={Callback::from(|e: MouseEvent| {
                                e.target_unchecked_into::<HtmlInputElement>().select();
                            })} />
                    </div>
                }
                <button type="button" class="pp-btn subtle pp-leave" onclick={link.callback(|_| GameMsg::AskLeave)} disabled={self.leaving}>
                    if tournament {
                        <span aria-hidden="true">{"‹\u{a0}"}</span>{"Event page"}
                    } else if self.leaving {
                        {"Leaving..."}
                    } else if live && !self.replaced {
                        // Phones have no site navigation on this page: say
                        // where the button leads.
                        <span class="pp-wide-only">{"Leave table"}</span>
                        <span class="pp-narrow-only"><span aria-hidden="true">{"‹ "}</span>{ if self.club.is_some() { "Leave to club" } else { "Leave to lobby" } }</span>
                    } else if self.club.is_some() {
                        <span aria-hidden="true" class="pp-narrow-only">{"‹ "}</span>{"Back to club"}
                    } else {
                        <span aria-hidden="true" class="pp-narrow-only">{"‹ "}</span>{"Back to lobby"}
                    }
                </button>
            </header>
        }
    }

    /// "Club game · <club>", linking to the club's page.
    fn view_club_label(&self) -> Html {
        let Some(club) = &self.club else { return html! {} };
        html! {
            <Link<AppRoute> to={AppRoute::Club { id: club.id.clone() }} classes="pp-club-label">
                { if club.name.is_empty() { "Club game".to_string() } else { format!("Club game · {}", club.name) } }
            </Link<AppRoute>>
        }
    }

    fn view_buy_in(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let Some(config) = &self.config else { return html! {} };
        let joining = self.stage == Stage::Joining;
        let full = self.players.len() >= config.max_players as usize;
        let on_submit = link.callback(|e: SubmitEvent| {
            e.prevent_default();
            GameMsg::SubmitBuyIn
        });
        // Maintenance, the freeze, or a seat request without a known
        // result: no buy-in can start, and the reason is said.
        let hold = launch::funding_hold();
        let moved_to = self.moved_away();
        let closed = joining || self.seat_check || self.seat_hold || hold.is_some() || moved_to.is_some() || self.buy_in_closed();
        let seat_held = self.error.as_deref() == Some(launch::SEAT_HELD_TEXT);
        let watch_only = self.watch_only();
        html! {
            <div class={classes!("pp-notice", self.community.is_some().then_some("pp-community"))}>
                <h2>{ if watch_only { super::community::WATCH_ONLY_TITLE } else if full { "This table is full" } else { "Take a seat" } }</h2>
                <p>{format!("{} of {} seats taken", self.players.len(), config.max_players)}</p>
                if watch_only {
                    // A viewer: no seat can be reserved or bought, and
                    // nothing here asks for one.
                    <p class="pp-gate" role="status" data-gate="watch-only">{super::community::WATCH_ONLY_TEXT}</p>
                    <div class="pp-notice-actions">
                        <Link<AppRoute> to={AppRoute::Community} classes="pp-btn subtle">{"Back to your groups"}</Link<AppRoute>>
                    </div>
                } else if full {
                    <p>{"A seat opens when a player leaves. If an invitation or a seat alert brought you here, the seat was taken before you arrived: neither holds a seat."}</p>
                    <div class="pp-notice-actions">
                        <button type="button" class="pp-btn" onclick={link.callback(|_| GameMsg::Reconnect)}>{"Check again"}</button>
                        <Link<AppRoute> to={self.home_route()} classes="pp-btn subtle">{ if self.community.is_some() { "Back to your groups" } else if self.club.is_some() { "Back to club" } else { "Back to lobby" } }</Link<AppRoute>>
                    </div>
                } else {
                    if self.table_active {
                        <p>{"A hand is in progress. You will be dealt in when the next hand starts."}</p>
                    } else if self.players.is_empty() {
                        <p>{"You will be the first player here. A hand starts once a second player sits down."}</p>
                    }
                    if self.arrival_lost {
                        <div class="pp-gate" role="alert" data-gate="arrival-lost">
                            <p><strong>{"Your seat here was released."}</strong>{" You were moved to this table, but the page did not connect within the 30 seconds the seat is held for. The table then gave the seat up and your chips went back to your wallet. Check your balance before buying in again; nothing is bought for you."}</p>
                        </div>
                    }
                    if let Some(table_id) = &moved_to {
                        <div class="pp-gate" role="status" data-gate="moved">
                            <p><strong>{"You were moved from this table to a busier one."}</strong>{" Your seat and your chips are there; there is nothing to buy in for here."}</p>
                            <Link<AppRoute> to={AppRoute::Game { room_id: table_id.clone() }} classes="pp-btn">{"Go to your seat"}</Link<AppRoute>>
                        </div>
                    } else if self.seat_check {
                        <p class="pp-note" role="status" data-gate="checking">{"Checking whether a seat is already reserved for you here..."}</p>
                    } else if self.seat_hold {
                        <div class="pp-gate" role="status" data-gate="seat-unknown">
                            <p>{launch::SEAT_UNKNOWN_TEXT}</p>
                            <button type="button" class="pp-btn subtle" onclick={link.callback(|_| GameMsg::CheckSeatAgain)}>{"Check again"}</button>
                        </div>
                    } else if let Some(hold) = &hold {
                        <p class="pp-gate" role="status" data-gate="hold">{hold}</p>
                    }
                    { self.view_join_doubt(ctx) }
                    if seat_held {
                        <div class="pp-notice-actions" data-gate="seat-held">
                            <Link<AppRoute> to={AppRoute::Lobby} classes="pp-btn subtle">{"Go to the lobby's waitlist"}</Link<AppRoute>>
                        </div>
                    }
                    <form class="pp-buy-in" onsubmit={on_submit}>
                        <label for="pp-buy-in-field">
                            {format!("Buy-in ({} to {} chips)", money(config.min_buy_in), money(config.max_buy_in))}
                        </label>
                        <input id="pp-buy-in-field" type="number" inputmode="numeric" step="1"
                            min={config.min_buy_in.to_string()} max={config.max_buy_in.to_string()}
                            value={self.buy_in.clone()} disabled={closed}
                            oninput={link.callback(|e: InputEvent| GameMsg::SetBuyIn(input_value(&e)))} />
                        if self.community.is_some() {
                            <p class="pp-note pp-club-note">{"This is a private game of one of your groups: only its members invited as players can sit down, and there is no table password. The buy-in is taken from your wallet's chips when you sit down."}</p>
                        } else if self.club.is_some() {
                            <p class="pp-note pp-club-note">{"This is a private club game: only the club's members can sit down, and there is no table password."}</p>
                        } else if config.needs_password() {
                            <p class="pp-note">{"Sitting down needs the password its players share."}</p>
                            <label for="pp-password-field">{"Table password"}</label>
                            <input id="pp-password-field" type="password" autocomplete="off"
                                value={self.password.clone()} disabled={joining}
                                oninput={link.callback(|e: InputEvent| GameMsg::SetPassword(input_value(&e)))} />
                        }
                        <button type="submit" class="pp-btn" disabled={closed}>
                            { if joining { "Sitting down..." } else { "Sit down" } }
                        </button>
                    </form>
                }
                { self.view_briefing(ctx) }
                if self.can_close_table() {
                    <div class="pp-close-table">
                        if self.close_confirm {
                            <p role="alert">{"Close this table for good? Nobody is seated, so no chips are in play. It disappears from the club's games and cannot be reopened."}</p>
                            <div class="pp-notice-actions">
                                <button type="button" class="pp-btn danger" disabled={self.closing}
                                    onclick={link.callback(|_| GameMsg::CloseTable)}>
                                    { if self.closing { "Closing..." } else { "Close the table" } }
                                </button>
                                <button type="button" class="pp-btn subtle" disabled={self.closing}
                                    onclick={link.callback(|_| GameMsg::AskClose(false))}>{"Keep it open"}</button>
                            </div>
                        } else {
                            <p class="pp-note">{"As a club manager you can close this table while nobody is seated."}</p>
                            <button type="button" class="pp-btn subtle pp-close-table-btn"
                                onclick={link.callback(|_| GameMsg::AskClose(true))}>{"Close table"}</button>
                        }
                    </div>
                }
            </div>
        }
    }

    fn view_leave_dialog(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let my_stake = self.contributed.get(&self.my_id()).copied().unwrap_or(0);
        if self.is_tournament() {
            return html! {
                <div class="pp-overlay">
                    <div class="pp-dialog" role="alertdialog" aria-modal="true" aria-labelledby="pp-leave-title" aria-describedby="pp-leave-text">
                        <h2 id="pp-leave-title">{"Leave the table while you are still in?"}</h2>
                        <p id="pp-leave-text">
                            {"Your seat and chips stay in the tournament. While you are away your blinds are still posted, and the clock plays your hands: it checks when that is free and folds when you face a bet. Come back to this page to play on."}
                        </p>
                        <div class="pp-notice-actions">
                            <button type="button" class="pp-btn" autofocus=true onclick={link.callback(|_| GameMsg::CancelLeave)}>{"Keep playing"}</button>
                            <button type="button" class="pp-btn danger" onclick={link.callback(|_| GameMsg::Leave)}>{"Go to the event page"}</button>
                        </div>
                    </div>
                </div>
            };
        }
        html! {
            <div class="pp-overlay">
                <div class="pp-dialog" role="alertdialog" aria-modal="true" aria-labelledby="pp-leave-title" aria-describedby="pp-leave-text">
                    <h2 id="pp-leave-title">{"Leave in the middle of a hand?"}</h2>
                    <p id="pp-leave-text">
                        { if my_stake > 0 {
                            format!("You will fold this hand and give up the {} chips you have put into the pot.", money(my_stake))
                        } else {
                            "You will fold this hand.".to_string()
                        } }
                    </p>
                    <div class="pp-notice-actions">
                        <button type="button" class="pp-btn" autofocus=true onclick={link.callback(|_| GameMsg::CancelLeave)}>{"Keep playing"}</button>
                        <button type="button" class="pp-btn danger" onclick={link.callback(|_| GameMsg::Leave)}>{"Fold and leave"}</button>
                    </div>
                </div>
            </div>
        }
    }

    fn seat_count(&self) -> i64 {
        self.config
            .as_ref()
            .map_or(6, |c| c.max_players as i64)
            .max(self.players.iter().map(|p| p.position + 1).max().unwrap_or(0))
            .max(2)
    }

    /// The player holds cards in the current hand, as far as we can tell.
    fn holds_cards(&self, player: &PlayerDto) -> bool {
        self.game.is_some()
            && !player.is_folded
            && player.status != "waiting"
            && (!self.pot_complete || self.contributed.contains_key(&player.id))
    }

    fn view_seat(&self, seat: i64, seat_count: i64, my_seat: i64) -> Html {
        let (lx, ly, px, py) = seat_position((seat - my_seat).rem_euclid(seat_count), seat_count);
        let style = format!("--lx:{:.2}%;--ly:{:.2}%;--px:{:.2}%;--py:{:.2}%;", lx, ly, px, py);
        let Some(player) = self.players.iter().find(|p| p.position == seat) else {
            if self.is_tournament() {
                // Nobody can sit down at a tournament table.
                return html! {};
            }
            return html! {
                <div class="pp-seat empty" {style}>
                    <span class="pp-seat-no">{format!("Seat {}", seat + 1)}</span>
                    <span>{"Open"}</span>
                </div>
            };
        };

        let game = self.game.as_ref();
        let is_me = player.id == self.my_id();
        let is_turn = self
            .betting_game()
            .map_or(false, |g| g.current_player.as_deref() == Some(player.id.as_str()));
        let is = |id: Option<&Option<String>>| id.and_then(|v| v.as_deref()) == Some(player.id.as_str());
        let is_dealer = is(game.map(|g| &g.dealer_id));
        let is_small_blind = is(game.map(|g| &g.small_blind_id));
        let is_big_blind = is(game.map(|g| &g.big_blind_id));
        let folded = game.is_some() && player.is_folded;
        let in_hand = self.holds_cards(player);
        let betting = self.betting_game().is_some();

        let won = self.winners.get(&player.id).copied();
        let status = if let Some(amount) = won.filter(|_| !is_turn) {
            Some(html! {
                <div class="pp-seat-status won">
                    <span aria-hidden="true">{"★ "}</span>
                    { match amount { Some(amount) => format!("Won {}", money(amount)), None => "Winner".to_string() } }
                </div>
            })
        } else if is_turn {
            let waited = ((now() - self.turn_since) / 1000.0).max(0.0) as i64;
            let time_bank = self.config.as_ref().map_or(0, |c| c.time_bank);
            // A server that sets a deadline folds the player when it passes:
            // count down to it. Otherwise show the time taken so far.
            let left = self.turn_seconds_left();
            let over = match left {
                Some(left) => left <= 5,
                None => time_bank > 0 && waited > time_bank,
            };
            let title = match left {
                Some(_) => "Time left to act. When it runs out the server checks if that is free and folds otherwise.".to_string(),
                None => format!("Time taken. The table's time bank is {} seconds; the server does not enforce it.", time_bank),
            };
            Some(html! {
                <div class={classes!("pp-seat-status", "turn", over.then_some("over"))}>
                    <span aria-hidden="true">{"▶ "}</span>
                    { if player.is_active() { "To act " } else { "Away " } }
                    <span class="pp-clock" {title}>{clock(left.unwrap_or(waited))}</span>
                </div>
            })
        } else if player.awaiting_arrival {
            // Moved here from another table: the seat and stack are held
            // while they connect; no cards and no blinds until then.
            Some(html! {
                <div class="pp-seat-status arriving" data-arriving="true"
                    title="Moved here from another table. The seat and the chips are reserved for up to 30 seconds while they connect; no cards or blinds until then.">
                    { if is_me { "Connecting you…" } else { "Arriving" } }
                </div>
            })
        } else if !player.is_active() {
            Some(html! {
                <div class="pp-seat-status away"
                    title={ if self.is_tournament() { "Their blinds are still posted. The clock checks for them when it is free and folds when they face a bet." } else { "This player's connection dropped" } }>
                    {"Disconnected"}
                </div>
            })
        } else if folded {
            Some(html! { <div class="pp-seat-status">{"Folded"}</div> })
        } else if player.chips <= 0 {
            Some(html! { <div class="pp-seat-status allin">{ if betting && in_hand { "All in" } else { "Out of chips" } }</div> })
        } else if betting && (player.status == "waiting" || (is_me && self.hole_cards.is_empty())) {
            Some(html! { <div class="pp-seat-status">{"In next hand"}</div> })
        } else {
            None
        };

        let label = format!(
            "Seat {}: {}{}, {} in chips{}{}",
            seat + 1,
            player.username,
            if is_me { " (you)" } else { "" },
            money(player.chips),
            if is_turn { ", to act" } else { "" },
            if folded { ", folded" } else { "" },
        );
        let classes = classes!(
            "pp-seat",
            is_me.then_some("me"),
            is_turn.then_some("turn"),
            folded.then_some("folded"),
            won.is_some().then_some("winner"),
            (!player.is_active() && !player.awaiting_arrival).then_some("away"),
            player.awaiting_arrival.then_some("arriving"),
        );
        html! {
            <div class={classes} {style} role="group" aria-label={label}>
                <div class="pp-badges">
                    if is_me { <span class="pp-badge you">{"You"}</span> }
                    if is_dealer { <span class="pp-badge dealer" title="Dealer button">{"D"}</span> }
                    if is_small_blind { <span class="pp-badge" title="Small blind">{"SB"}</span> }
                    if is_big_blind { <span class="pp-badge" title="Big blind">{"BB"}</span> }
                    if betting && in_hand && player.chips <= 0 { <span class="pp-badge allin">{"All in"}</span> }
                </div>
                <div class="pp-seat-who">
                    // Drawn only when the player wears a frame (see game.css).
                    <FramedAvatar class="pp-seat-frame" player_id={Some(player.id.clone())} initial={player.username.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()} />
                    <div class="pp-seat-name" title={player.username.clone()}>{&player.username}</div>
                </div>
                <TitleText class="pp-seat-title" player_id={Some(player.id.clone())} />
                if !is_me && self.user.is_some() {
                    <a class="pp-seat-report" target="_blank" rel="opener"
                        href={report_href(self.game.as_ref().and_then(|game| game.game_id.as_deref()), Some((&player.id, &player.username)))}
                        title={format!("Report {} to the support team (opens in a new tab)", player.username)}
                        aria-label={format!("Report {}", player.username)}>{"Report"}</a>
                }
                <div class="pp-seat-chips">{money(player.chips)}</div>
                if is_me && !self.hole_cards.is_empty() {
                    <div class={classes!("pp-seat-cards", (self.hole_cards.len() > 2).then_some("many"))}>
                        { for self.hole_cards.iter().map(|card| card_face(card, "hole")) }
                    </div>
                } else if let Some(cards) = self.revealed.get(&player.id).filter(|_| !is_me) {
                    <div class={classes!("pp-seat-cards", (cards.len() > 2).then_some("many"))}>
                        { for cards.iter().map(|card| card_face(card, "hole")) }
                    </div>
                } else if in_hand && !is_me {
                    <div class="pp-seat-cards" aria-label={format!("{} face-down cards", self.hole_card_count())} role="img">
                        { for (0..self.hole_card_count()).map(|_| card_back("mini")) }
                    </div>
                }
                { for status }
                if player.current_bet > 0 && betting {
                    <div class="pp-seat-bet" title="Chips bet in this betting round">
                        <span class="pp-chip" aria-hidden="true"></span>
                        {format!("Bet {}", money(player.current_bet))}
                    </div>
                }
            </div>
        }
    }

    /// (message, offer a manual retry) for a table with no hand running.
    fn idle_text(&self) -> (String, bool) {
        if self.is_tournament() {
            return (self.tournament_idle_text(), false);
        }
        if self.players.len() < 2 {
            let text = if self.me().is_some() && self.club.is_some() {
                "You are the only player here. Other members can sit down from the club's page; a hand starts when a second player sits down."
            } else if self.me().is_some() {
                "You are the only player here. Share the table ID to invite someone; a hand starts when a second player sits down."
            } else {
                "Waiting for players to sit down."
            };
            return (text.to_string(), false);
        }
        if self.eligible_players().count() < 2 {
            let reasons: Vec<String> = self
                .players
                .iter()
                .filter(|p| !(p.is_active() && p.chips > 0))
                .map(|p| {
                    let who = if p.id == self.my_id() { "You are".to_string() } else { format!("{} is", p.username) };
                    if p.is_active() { format!("{} out of chips.", who) } else { format!("{} disconnected.", who) }
                })
                .collect();
            return (
                format!("A hand needs two connected players with chips. {}", reasons.join(" ")),
                false,
            );
        }
        if self.reseat_attempts >= MAX_RESEAT_ATTEMPTS && self.stand.is_none() {
            return (
                format!(
                    "The server has not dealt a hand after {} attempts to start one. It may be waiting for a player to connect.",
                    MAX_RESEAT_ATTEMPTS
                ),
                true,
            );
        }
        ("Dealing the next hand...".to_string(), false)
    }

    fn view_center(&self, ctx: &Context<Self>) -> Html {
        let note = self.hand_note.as_ref().map(|(text, _)| html! { <div class="pp-hand-note">{text}</div> });
        let Some(game) = &self.game else {
            let (text, retry) = self.idle_text();
            return html! {
                <div class="pp-center">
                    <div class="pp-idle" role="status">{text}</div>
                    if retry && self.me().is_some() {
                        <button type="button" class="pp-btn small" onclick={ctx.link().callback(|_| GameMsg::RetryDeal)}>{"Try to deal again"}</button>
                    }
                    { for note }
                </div>
            };
        };
        let board: Vec<String> = game.community_cards.iter().map(CardDto::spoken).collect();
        let board_label = if board.is_empty() {
            "Community cards: none yet".to_string()
        } else {
            format!("Community cards: {}", board.join(", "))
        };
        let betting = game.is_betting_round();
        let pot = self.hand_pot();
        html! {
            <div class="pp-center">
                <div class="pp-phase">
                    <span class="pp-phase-name">{game.phase_label()}</span>
                    if let Some(label) = self.hand_label() {
                        <span class="pp-hand-no">{label}</span>
                    }
                </div>
                <div class="pp-board" role="group" aria-label={board_label}>
                    { for game.community_cards.iter().map(|card| card_face(card, "board")) }
                    { for (game.community_cards.len()..5).map(|_| html! { <div class="pp-card slot" aria-hidden="true"></div> }) }
                </div>
                if betting {
                    <div class="pp-pot">
                        <span class="pp-pot-total" title={ if self.pot_is_exact() { "All chips bet in this hand" } else { "Chips bet since you connected; earlier bets in this hand were not seen" } }>
                            { if self.pot_is_exact() { format!("Pot {}", money(pot)) } else { format!("Pot {}+", money(pot)) } }
                        </span>
                        if game.pot > 0 && game.pot < pot {
                            <span class="pp-pot-street">{format!("This round {}", money(game.pot))}</span>
                        }
                    </div>
                } else if self.is_tournament() {
                    if self.waiting_for_tables() || self.event().map_or(false, |event| event.status.is_over()) {
                        <div class="pp-idle" role="status">{self.tournament_idle_text()}</div>
                    }
                } else if self.stall_reason().is_none()
                    && self.finished_since.map_or(false, |since| now() - since > FINISHED_GRACE_MS)
                {
                    <div class="pp-idle" role="status">
                        { if self.eligible_players().count() < 2 {
                            self.idle_text().0
                        } else {
                            "Waiting for the server to start the next hand...".to_string()
                        } }
                    </div>
                }
                { for note }
            </div>
        }
    }

    fn view_table(&self, ctx: &Context<Self>) -> Html {
        let seat_count = self.seat_count();
        let my_seat = self
            .my_seat()
            .or_else(|| self.sat_out.and_then(|s| s.seat))
            .unwrap_or(0);
        html! {
            <>
            if self.is_tournament() {
                { self.view_tournament_bar(ctx) }
            }
            // Once for the whole table view: seated, watching or rebuying.
            { self.view_join_doubt(ctx) }
            <div class="pp-body">
                <section class="pp-table-wrap" aria-label="Poker table">
                    <div class={classes!("pp-stage", format!("seats-{}", seat_count))}>
                        <div class="pp-felt" aria-hidden="true"></div>
                        { for (0..seat_count).map(|seat| self.view_seat(seat, seat_count, my_seat)) }
                        { self.view_center(ctx) }
                    </div>
                </section>
                <div class="pp-side">
                    { self.view_controls(ctx) }
                    { self.view_log() }
                    { self.view_chat(ctx) }
                </div>
            </div>
            </>
        }
    }

    fn view_my_hand(&self) -> Html {
        if self.hole_cards.is_empty() || self.game.is_none() {
            return html! {};
        }
        let cards: Vec<String> = self.hole_cards.iter().map(CardDto::short).collect();
        let board = self.game.as_ref().map(|g| g.community_cards.as_slice()).unwrap_or_default();
        let made = hand_rank::describe_for(self.game_type(), &self.hole_cards, board);
        let rank_title = if self.hole_card_count() == 4 {
            "The best hand you can make right now. In Omaha a hand is exactly two of your cards with three from the board."
        } else {
            "The best hand you can make right now from your cards and the board"
        };
        html! {
            <div class="pp-my-hand">
                <span class="pp-my-hand-label">{"Your cards"}</span>
                <span class="pp-my-hand-cards">{cards.join(" ")}</span>
                if let Some(made) = made {
                    <span class="pp-my-hand-rank" title={rank_title}>{made}</span>
                }
            </div>
        }
    }

    /// The buy-in form of the controls panel: `title` names the amount field
    /// and `action` the button.
    fn view_rebuy(&self, ctx: &Context<Self>, enabled: bool, title: &str, action: &str) -> Html {
        let link = ctx.link();
        let Some(config) = &self.config else { return html! {} };
        let valid = self.rebuy_amount().is_some();
        let hold = launch::funding_hold().or_else(|| self.move_hold());
        let busy = self.rest_joining || self.stand.is_some() || hold.is_some() || self.buy_in_closed();
        let on_submit = link.callback(|e: SubmitEvent| {
            e.prevent_default();
            GameMsg::Rebuy
        });
        html! {
            <form class="pp-rebuy" onsubmit={on_submit}>
                <label for="pp-rebuy-field">{format!("{} ({} to {} chips)", title, money(config.min_buy_in), money(config.max_buy_in))}</label>
                <div class="pp-row">
                    <input id="pp-rebuy-field" type="number" inputmode="numeric" step="1"
                        min={config.min_buy_in.to_string()} max={config.max_buy_in.to_string()}
                        value={self.rebuy_input.clone()}
                        oninput={link.callback(|e: InputEvent| GameMsg::SetRebuy(input_value(&e)))} />
                    <button type="submit" class="pp-btn" disabled={!enabled || !valid || busy}>
                        { if self.rest_joining { "Sitting down..." } else { action } }
                    </button>
                </div>
                if config.needs_password() && !self.members_only() && self.sat_out.is_some() {
                    <label for="pp-rebuy-password">{"Table password"}</label>
                    <input id="pp-rebuy-password" type="password" autocomplete="off" value={self.password.clone()}
                        oninput={link.callback(|e: InputEvent| GameMsg::SetPassword(input_value(&e)))} />
                }
                if !valid {
                    <p class="pp-note warn">{format!("Enter a whole number from {} to {}", money(config.min_buy_in), money(config.max_buy_in))}</p>
                }
                if let Some(hold) = &hold {
                    <p class="pp-gate" role="status" data-gate="hold">{hold}</p>
                }
                if self.action_error.as_deref() == Some(launch::SEAT_HELD_TEXT) {
                    <Link<AppRoute> to={AppRoute::Lobby} classes="pp-btn subtle small">{"Go to the lobby's waitlist"}</Link<AppRoute>>
                }
            </form>
        }
    }

    fn view_turn(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let Some(game) = self.betting_game() else { return html! {} };
        let Some(me) = self.me() else { return html! {} };
        let ready = self.can_act();
        let to_call = self.to_call();
        let can_call = self.can_call();
        let wager = self.wager_bounds();

        if self.hole_cards.is_empty() {
            return html! {
                <>
                    <div class="pp-turn-banner">{"The table is waiting for you"}</div>
                    <p class="pp-note">{"You sat down during this hand and hold no cards, but the server has put you in the betting order. Folding lets the others carry on; it happens automatically in a moment."}</p>
                    <div class="pp-row">
                        <button type="button" class="pp-action fold" disabled={!ready} onclick={link.callback(|_| GameMsg::Act("fold"))}>{"Fold"}</button>
                    </div>
                </>
            };
        }

        let wager_view = wager.map(|wager| {
            let Wager { min, max, my_bet, opening, all_in } = wager;
            let pot_limit = self.pot_limit();
            let total = self.bet_total();
            let valid = total.filter(|t| (min..=max).contains(t));
            let pot = self.hand_pot();
            let sized = |num: i64, den: i64| {
                let amount = if opening { pot * num / den } else { game.current_bet + (pot + to_call) * num / den };
                amount.clamp(min, max)
            };
            // Under pot limit the pot-sized bet is the most there is.
            let quick = if pot_limit {
                [("Min", min), ("½ pot", sized(1, 2)), ("¾ pot", sized(3, 4)), (if all_in { "All in" } else { "Pot" }, max)]
            } else {
                [("Min", min), ("½ pot", sized(1, 2)), ("Pot", sized(1, 1)), ("Max", max)]
            };
            let label = match valid {
                Some(total) if total == max && all_in => format!("All in {}", money(max)),
                Some(total) if opening => format!("Bet {}", money(total)),
                Some(total) => format!("Raise to {}", money(total)),
                None if opening => "Bet".to_string(),
                None => "Raise".to_string(),
            };
            let on_submit = link.callback(|e: SubmitEvent| {
                e.prevent_default();
                GameMsg::Wager
            });
            let on_input = link.callback(|e: InputEvent| GameMsg::SetBet(input_value(&e)));
            let slider_value = total.unwrap_or(min).clamp(min, max);
            let field_label = if opening { "Bet amount in chips" } else { "Raise to, in chips (your total bet this round)" };
            html! {
                <form class="pp-wager" onsubmit={on_submit}>
                    <div class="pp-row pp-quick" role="group" aria-label="Bet sizes">
                        { for quick.iter().map(|(name, amount)| {
                            let amount = *amount;
                            html! {
                                <button type="button" class={classes!("pp-chip-btn", (valid == Some(amount)).then_some("on"))}
                                    disabled={!ready} aria-pressed={(valid == Some(amount)).to_string()}
                                    aria-label={format!("{}: {}", name, money(amount))}
                                    onclick={link.callback(move |_| GameMsg::SetBet(amount.to_string()))}>
                                    {*name}
                                </button>
                            }
                        }) }
                    </div>
                    <div class="pp-row">
                        <input type="range" class="pp-slider" aria-label={field_label} disabled={!ready || min == max}
                            min={min.to_string()} max={max.to_string()} step="1"
                            value={slider_value.to_string()} oninput={on_input.clone()} />
                        <span class="pp-money-field">
                            <input type="number" inputmode="numeric" class="pp-bet-input" aria-label={field_label}
                                aria-invalid={valid.is_none().to_string()} disabled={!ready}
                                min={min.to_string()} max={max.to_string()} step="1"
                                value={self.bet_input.clone()} oninput={on_input} />
                        </span>
                    </div>
                    if valid.is_none() {
                        <p class="pp-note warn">
                            { if min == max && all_in {
                                format!("Enter {} (all in)", money(min))
                            } else if pot_limit && !all_in {
                                format!("Enter an amount from {} to {} (pot limit)", money(min), money(max))
                            } else {
                                format!("Enter an amount from {} to {}", money(min), money(max))
                            } }
                        </p>
                    } else if pot_limit && !all_in && valid == Some(max) {
                        <p class="pp-note">{format!("Pot limit: {} is the most you can make it", money(max))}</p>
                    } else if !opening {
                        <p class="pp-note">{format!("Adds {} chips to the {} in front of you", money(valid.unwrap_or(min) - my_bet), money(my_bet))}</p>
                    }
                    <button type="submit" class="pp-action raise" disabled={!ready || valid.is_none()}>
                        {label}<kbd aria-hidden="true">{"R"}</kbd>
                    </button>
                </form>
            }
        });

        let all_in_call = can_call && me.chips < to_call;
        let left = self.turn_seconds_left();
        html! {
            <div class="pp-turn">
                <div class="pp-turn-banner">
                    <span aria-hidden="true">{"▶ "}</span>
                    <span>{ if to_call > 0 { format!("Your turn: {} to call", money(to_call)) } else { "Your turn".to_string() } }</span>
                    // The bar this becomes on small screens can cover our seat.
                    <span class="pp-turn-cards" aria-hidden="true">
                        { for self.hole_cards.iter().map(|card| html! {
                            <span class={ if card.is_red() { "red" } else { "black" } }>{card.short()}</span>
                        }) }
                    </span>
                    if let Some(left) = left {
                        <span class={classes!("pp-turn-clock", (left <= 5).then_some("over"))} title="Time left to act">{clock(left)}</span>
                    }
                </div>
                if !self.players.iter().any(|p| p.id != me.id && !p.is_folded) {
                    <p class="pp-note warn">{"Everyone else has left this hand. The server still waits for your action before it ends the hand."}</p>
                }
                <div class="pp-row">
                    <button type="button" class="pp-action fold" disabled={!ready} onclick={link.callback(|_| GameMsg::Act("fold"))}>
                        {"Fold"}<kbd aria-hidden="true">{"F"}</kbd>
                    </button>
                    if to_call == 0 {
                        <button type="button" class="pp-action call" disabled={!ready} onclick={link.callback(|_| GameMsg::Act("check"))}>
                            {"Check"}<kbd aria-hidden="true">{"C"}</kbd>
                        </button>
                    } else {
                        <button type="button" class="pp-action call" disabled={!ready || !can_call} onclick={link.callback(|_| GameMsg::Act("call"))}>
                            { if all_in_call {
                                format!("Call all in {}", money(self.call_cost()))
                            } else {
                                format!("Call {}", money(to_call))
                            } }
                            <kbd aria-hidden="true">{"C"}</kbd>
                        </button>
                    }
                </div>
                if to_call > 0 && !can_call {
                    <p class="pp-note warn">
                        {format!(
                            "The call is {} chips and you have {}. This server does not accept an all-in call for less, so the only action it will take from you is a fold.",
                            money(to_call), money(me.chips)
                        )}
                    </p>
                } else if all_in_call {
                    <p class="pp-note">{format!(
                        "The bet is {} chips more and you have {}: calling puts you all in for what you have.",
                        money(to_call), money(me.chips)
                    )}</p>
                } else if wager.is_none() && to_call == 0 && me.chips <= 0 {
                    <p class="pp-note">{"You are all in. The server still asks for a check each round; it is sent for you."}</p>
                } else if wager.is_none() && can_call {
                    <p class="pp-note">{"Calling takes all your chips, so you cannot raise."}</p>
                }
                { for wager_view }
                <p class="pp-keys">{"Keys: F fold, C check or call, R bet or raise"}</p>
            </div>
        }
    }

    fn view_controls(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let me = self.me();
        let waiting_on = self
            .betting_game()
            .and_then(|g| g.current_player.as_deref())
            .and_then(|id| self.players.iter().find(|p| p.id == id));

        let tournament = self.is_tournament();
        let event_running = self.event().map_or(false, |event| event.status == crate::services::tournament_service::TournamentStatus::Running);
        let body = if tournament && (me.is_none() || !event_running || self.tourney.watch.is_some() || self.game.is_none()) {
            self.view_tournament_status(ctx)
        } else if let Some(sat_out) = self.sat_out {
            let (status, note, title, action) = match sat_out.why {
                Away::SatOut { cashed_out: true } => (
                    "You are sitting out and watching the table.",
                    format!("Your {} chips went back to your wallet and your seat is free for others. Sitting down again is a new buy-in.", money(sat_out.chips)),
                    "Buy-in",
                    "Sit back down",
                ),
                Away::SatOut { cashed_out: false } => (
                    "You are sitting out and watching the table.",
                    format!("You stood up with {} chips. Your seat is free for others until you sit down again.", money(sat_out.chips)),
                    "Buy-in",
                    "Sit back down",
                ),
                Away::Bust => (
                    "You are out of chips.",
                    "You lost your last chips and the server gave up your seat. Buy in again to keep playing.".to_string(),
                    "Buy-in",
                    "Buy in",
                ),
                Away::Removed => (
                    "You are no longer seated at this table.",
                    "The server gave up your seat (it does that after a player has been disconnected for about 30 seconds). Buy in again to keep playing.".to_string(),
                    "Buy-in",
                    "Buy in",
                ),
                Away::Maintenance => (
                    "Maintenance began and this table settled its seats.",
                    "The hand in play was finished first; then every seat here was released and your chips went back to your wallet. You can sit down again when the maintenance is over.".to_string(),
                    "Buy-in",
                    "Buy in",
                ),
                Away::Moving => (
                    "Your seat here was released.",
                    "Checking with the server whether you were moved to a busier table. This takes a few seconds; there is nothing to pay.".to_string(),
                    "Buy-in",
                    "Buy in",
                ),
                Away::MoveUnsettled => (
                    "Your move to another table is not confirmed yet.",
                    launch::MOVE_UNSETTLED_TEXT.to_string(),
                    "Buy-in",
                    "Buy in",
                ),
                Away::ArrivalLost => (
                    "Your seat here was released.",
                    "You were moved to this table, but the page did not connect within the 30 seconds the seat is held for. The table gave the seat up and your chips went back to your wallet. Check your balance before buying in again.".to_string(),
                    "Buy-in",
                    "Buy in",
                ),
                Away::MoveFailed => (
                    "You were not moved, and you are no longer seated here.",
                    launch::MOVE_FAILED_TEXT.to_string(),
                    "Buy-in",
                    "Buy in",
                ),
            };
            html! {
                <>
                    <div class={classes!("pp-status", (sat_out.why == Away::Bust).then_some("warn"))}>{status}</div>
                    <p class="pp-note" data-away={match sat_out.why {
                        Away::SatOut { .. } => "sat-out",
                        Away::Bust => "bust",
                        Away::Removed => "removed",
                        Away::Maintenance => "maintenance",
                        Away::Moving => "moving",
                        Away::MoveUnsettled => "move-unsettled",
                        Away::MoveFailed => "move-failed",
                        Away::ArrivalLost => "arrival-lost",
                    }}>{note}</p>
                    if sat_out.why == Away::MoveUnsettled {
                        <button type="button" class="pp-btn subtle small" onclick={link.callback(|_| GameMsg::MoveCheck)}>{"Check again"}</button>
                    }
                    { self.view_rebuy(ctx, true, title, action) }
                    if self.betting_game().is_some() {
                        <p class="pp-note">{"If you sit down during a hand you are dealt in on the next one."}</p>
                    }
                </>
            }
        } else if let Some(stand) = self.stand {
            let text = match stand {
                Stand::Leaving(StandReason::Redeal) | Stand::Joining { .. } if self.game.is_none() => "Asking the server to deal...",
                Stand::Leaving(StandReason::SitOut) => "Standing up...",
                _ => "Returning to your seat...",
            };
            html! { <div class="pp-status" role="status">{text}</div> }
        } else if let Some(me) = me {
            if !me.is_active() && !self.modern {
                html! {
                    <div class="pp-status" role="status">
                        { if self.repair_attempts >= MAX_REPAIR_ATTEMPTS && !self.repairing {
                            "The server still lists you as disconnected and will not accept your actions. Leave the table and sit down again."
                        } else {
                            "Restoring your seat after a reconnect..."
                        } }
                    </div>
                }
            } else if let Some(reason) = self.stall_reason() {
                html! {
                    <>
                        <div class="pp-status warn" role="status">{reason}</div>
                        <p class="pp-note">{"This is a limitation of the server. To keep playing, leave and open a new table."}</p>
                    </>
                }
            } else if self.game.is_none() {
                let (text, _) = self.idle_text();
                html! { <div class="pp-status">{text}</div> }
            } else if self.betting_game().is_none() {
                let stuck = self.finished_since.map_or(false, |since| now() - since > FINISHED_GRACE_MS);
                html! {
                    <div class="pp-status">
                        { if tournament && self.waiting_for_tables() {
                            "Hand complete. The next round is dealt when every table has finished this one.".to_string()
                        } else if stuck && self.eligible_players().count() < 2 {
                            self.idle_text().0
                        } else {
                            "Hand complete. The next hand starts in a moment.".to_string()
                        } }
                    </div>
                }
            } else if self.is_my_turn() {
                self.view_turn(ctx)
            } else {
                let text = if me.is_folded {
                    "You folded. Waiting for the next hand.".to_string()
                } else if self.hole_cards.is_empty() {
                    "A hand is in progress. You will be dealt in on the next one.".to_string()
                } else {
                    match waiting_on {
                        Some(player) if !player.is_active() && tournament => format!(
                            "Waiting for {}, who is disconnected. When their clock runs out the server checks for them if that is free and folds them if they face a bet.",
                            player.username
                        ),
                        Some(player) if !player.is_active() => format!(
                            "Waiting for {}, who is disconnected. The server waits about 30 seconds for a reconnect.",
                            player.username
                        ),
                        Some(player) => format!("Waiting for {}", player.username),
                        None => "Waiting".to_string(),
                    }
                };
                html! { <div class="pp-status">{text}</div> }
            }
        } else {
            html! {}
        };

        // Out of chips with no hand running. (With a hand running a player
        // without chips is all in, not broke.)
        let broke = !tournament && self.sat_out.is_none() && self.betting_game().is_none() && me.map_or(false, |me| me.chips <= 0);
        let can_stand = self.can_stand() && self.stand.is_none();
        let can_rebuy = can_stand || self.can_rebuy_by_leaving();
        html! {
            <section class="pp-panel pp-controls" aria-label="Your actions">
                { self.view_my_hand() }
                { body }
                { self.view_maintenance_note() }
                if let Some((note, _)) = self.action_note {
                    <div class="pp-action-note" role="alert">{note}</div>
                }
                if let Some(error) = &self.action_error {
                    <div class="pp-action-error" role="alert">
                        <span class="pp-action-error-label">{"The table said: "}</span>{error}
                    </div>
                }
                if broke {
                    <div class="pp-broke">
                        { self.view_rebuy(ctx, can_rebuy, "Rebuy", "Rebuy") }
                        if !can_rebuy {
                            <p class="pp-note">{"The server lets you leave your seat to rebuy only between hands or after you have folded."}</p>
                        }
                    </div>
                }
                if me.is_some() && self.sat_out.is_none() && !tournament {
                    <div class="pp-seat-actions">
                        <button type="button" class="pp-btn subtle small" disabled={!can_stand}
                            title={ if !can_stand {
                                "Available between hands or after you fold"
                            } else if self.modern {
                                "Give up your seat and keep watching; your chips go back to your wallet"
                            } else {
                                "Give up your seat for now and keep watching"
                            } }
                            onclick={link.callback(|_| GameMsg::SitOut)}>
                            {"Sit out"}
                        </button>
                        if !can_stand && self.game.is_some() {
                            <span class="pp-note">{"Sit out is available after you fold or between hands"}</span>
                        }
                    </div>
                }
                { self.view_consent(ctx) }
            </section>
        }
    }

    /// Active maintenance at the table: a line under the controls. It adds
    /// to what is shown; the clock, the result of the hand and the state
    /// of the table stay as they are.
    fn view_maintenance_note(&self) -> Html {
        let Some(window) = status_service::maintenance().filter(|window| window.active) else { return html! {} };
        let text = if self.is_tournament() {
            if self.betting_game().is_some() {
                format!("Maintenance is in progress. This hand is played to its end; the tournament then waits and deals the next hand when the maintenance is over, in about {}. Your seat and chips are kept.", window.countdown())
            } else {
                format!("The tournament is waiting for the maintenance to end and deals the next hand then, in about {}. Your seat and chips are kept.", window.countdown())
            }
        } else if self.sat_out.is_some() {
            format!("Maintenance is in progress for about {} more. No new hand is dealt and nobody can sit down until it is over.", window.countdown())
        } else if self.betting_game().is_some() {
            format!("Maintenance is in progress. This hand is played to its end; then the table releases every seat and your chips go back to your wallet. Play can resume in about {}.", window.countdown())
        } else {
            format!("Maintenance is in progress for about {} more: no new hand is dealt. If you are still seated, the table releases your seat and your chips go back to your wallet.", window.countdown())
        };
        html! { <p class="pp-gate pp-maintenance-note" role="status" data-gate="maintenance">{text}</p> }
    }

    /// The player's own consent to be moved to a busier table when alone
    /// here. Off unless the player turned it on; changed only by the player.
    fn view_consent(&self, ctx: &Context<Self>) -> Html {
        if !self.can_consent() {
            return html! {};
        }
        let known = matchmaking_service::consolidation(&ctx.props().room_id);
        let on = known == Some(true);
        let onchange = ctx.link().callback(move |_: Event| GameMsg::Consent(!on));
        html! {
            <div class="pp-consent" data-testid="consolidation" data-consent={match known { Some(true) => "on", Some(false) => "off", None => "unknown" }}>
                <label>
                    <input type="checkbox" checked={on} disabled={self.consent_busy} {onchange} aria-describedby="pp-consent-hint" />
                    <span>{"Move me to a busier table when I am alone here"}</span>
                </label>
                <p id="pp-consent-hint" class="pp-note">{ if self.consent_busy { "Saving..." } else { launch::consent_hint(known, self.consent_read) } }</p>
                if let Some(error) = &self.consent_error {
                    <p class="pp-note warn" role="alert">{error}</p>
                }
            </div>
        }
    }

    fn view_log(&self) -> Html {
        html! {
            <section class="pp-panel pp-log" aria-labelledby="pp-log-title">
                <h2 id="pp-log-title" class="pp-panel-title">{"Hand history"}</h2>
                { self.view_progress_moment() }
                <div class="pp-lines" ref={self.log_ref.clone()} role="log" aria-label="Hand history" tabindex="0">
                    if self.log.is_empty() {
                        <p class="pp-empty">{"Bets, folds and new cards are listed here as they happen."}</p>
                    }
                    { for self.log.iter().map(|line| match line.kind {
                        LogKind::Hand => html! { <div class="pp-line hand">{&line.text}</div> },
                        // In a new tab, so that the seat here is kept; `rel="opener"`
                        // lets that tab share this tab's sign-in.
                        LogKind::HandLink => html! {
                            <div class="pp-line link">
                                <a href={format!("/hands/{}", line.text)} target="_blank" rel="opener"
                                    title="Opens the record of this hand in a new tab">{"View this hand"}</a>
                                <a class="pp-report" href={report_href(Some(&line.text), None)} target="_blank" rel="opener"
                                    title="Opens a report to the support team about this hand, in a new tab">{"Report"}</a>
                            </div>
                        },
                        LogKind::System => html! { <div class="pp-line system">{&line.text}</div> },
                        LogKind::Action => html! {
                            <div class="pp-line action"><span class="pp-who">{&line.who}</span>{" "}{&line.text}</div>
                        },
                    }) }
                </div>
            </section>
        }
    }

    pub(super) fn view_chat(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let on_submit = link.callback(|e: SubmitEvent| {
            e.prevent_default();
            GameMsg::SendChat
        });
        let seated = self.me().is_some();
        // Observers with a connection can chat too, but not while a hand
        // is being played or a tournament is running: the table refuses
        // those messages (`SPECTATOR_CHAT_DISABLED`).
        let connected = self.connected && self.socket.is_some();
        let spectators_off = connected && self.spectator_chat_closed();
        // Chat switched off by the staff, or paused for maintenance: the
        // status says so, or the table just refused a line for it.
        let off: Option<String> = status_service::feature_blocked(status_service::Feature::Chat)
            .map(str::to_string)
            .or_else(|| self.chat_gate.clone());
        let enabled = connected && !spectators_off && off.is_none();
        let length = self.chat_input.chars().count();
        let placeholder = if off.is_some() {
            "Chat is off for now"
        } else if spectators_off {
            "Chat is for seated players right now"
        } else if !seated && !enabled {
            "Chat opens when you are connected to the table"
        } else if !self.connected {
            "Reconnecting..."
        } else {
            "Message the table"
        };
        html! {
            <section class="pp-panel pp-chat" aria-labelledby="pp-chat-title">
                <h2 id="pp-chat-title" class="pp-panel-title">{"Chat"}</h2>
                <div class="pp-lines-wrap">
                    <div class="pp-lines" ref={self.chat_ref.clone()} role="log" aria-label="Table chat" tabindex="0"
                        onscroll={link.callback(|_| GameMsg::ChatScrolled)}>
                        if self.chat.is_empty() {
                            <p class="pp-empty">{"No messages yet. Say hello to the table."}</p>
                        }
                        { for self.chat.iter().map(|line| html! {
                            <div class={classes!("pp-line", "chat", line.mine.then_some("mine"))}>
                                <span class="pp-who">{&line.who}{":"}</span>{" "}{&line.text}
                            </div>
                        }) }
                    </div>
                    if self.unread_chat > 0 {
                        <button type="button" class="pp-unread" onclick={link.callback(|_| GameMsg::ChatToBottom)}>
                            { if self.unread_chat == 1 { "1 new message ↓".to_string() } else { format!("{} new messages ↓", self.unread_chat) } }
                        </button>
                    }
                </div>
                if let Some(reason) = &off {
                    <p class="pp-chat-muted pp-chat-off" role="status" data-chat-note="off">
                        {reason}{" You can still read what was said. Nothing you type is sent."}
                    </p>
                } else if spectators_off {
                    <p class="pp-chat-muted pp-chat-spectator" role="status" data-chat-note="spectators">
                        { if self.is_tournament() {
                            "You are watching: only seated players can chat while the tournament is running. You can still read the table's chat."
                        } else {
                            "You are watching: only seated players can chat while a hand is being played. You can chat between hands."
                        } }
                    </p>
                } else if let Some(note) = self.chat_blocked {
                    <p class="pp-chat-muted pp-chat-blocked" role="status" data-chat-note={match note {
                        ChatNote::Filtered => "filtered",
                        ChatNote::RateLimited => "rate",
                        ChatNote::TooFast => "too-fast",
                        ChatNote::Spectators => "spectators",
                        ChatNote::Blocked => "blocked",
                    }}>
                        <strong>{"Chat blocked."}</strong>{" "}{self.chat_note_text(note)}
                    </p>
                }
                if self.chat_muted && !spectators_off {
                    <p class="pp-chat-muted" role="status" data-chat-note="muted">
                        <strong>{"You are muted."}</strong>
                        { match (self.mute_end, self.mute_end_text()) {
                            (_, Some(until)) => format!(" A moderator has muted your chat until {}, so your message was not sent. It is kept below to send after that.", until),
                            (MuteEnd::Indefinite, _) => " A moderator has muted your chat until the staff lift it, so your message was not sent. It is kept below.".to_string(),
                            _ => " A moderator has muted your chat, so your message was not sent. The server did not say when the mute ends; your message is kept below to try again later.".to_string(),
                        } }
                    </p>
                }
                <form class="pp-chat-form" onsubmit={on_submit}>
                    <input type="text" {placeholder} aria-label="Chat message" maxlength={CHAT_MAX_LEN.to_string()}
                        autocomplete="off" value={self.chat_input.clone()} disabled={!enabled}
                        oninput={link.callback(|e: InputEvent| GameMsg::SetChat(input_value(&e)))} />
                    <button type="submit" class="pp-btn" disabled={!enabled || self.chat_input.trim().is_empty()}>{"Send"}</button>
                </form>
                if length + 40 >= CHAT_MAX_LEN {
                    <p class="pp-note pp-count" aria-live="polite">{format!("{} of {} characters", length, CHAT_MAX_LEN)}</p>
                }
            </section>
        }
    }
}
