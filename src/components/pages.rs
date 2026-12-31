// Static pages: home, poker rules, help and the 404 page.
use yew::prelude::*;
use yew_router::prelude::*;

use crate::types::AppRoute;
use crate::utils::validation::{STRONG_PASSWORD_HINT, USERNAME_MAX, USERNAME_MIN};

#[derive(Properties, PartialEq)]
pub struct HomePageProps {
    pub signed_in: bool,
}

#[function_component(HomePage)]
pub fn home_page(props: &HomePageProps) -> Html {
    crate::components::status::use_status();
    let registration_closed =
        crate::services::status_service::registration() == Some(crate::services::status_service::Registration::Closed);
    // A signed-in player opened someone's referral or offer link.
    let link_ignored = use_state(crate::services::referral_service::take_ignored_arrival);
    html! {
        <div class="home-page">
            <section class="hero-section">
                if *link_ignored && props.signed_in {
                    <p class="hero-note" id="home-link-ignored" role="status">
                        {"The link you opened carries a referral or offer code for new accounts. You are already signed in, so it was not used and nothing was kept. "}
                        <Link<AppRoute> to={AppRoute::Invite}>{"See your own invitation links"}</Link<AppRoute>>
                        {"."}
                    </p>
                }
                <h1 class="hero-title">{"Primo Poker"}</h1>
                <p class="hero-subtitle">
                    {"Real-time Texas Hold'em with friends, right in your browser."}
                </p>
                <div class="hero-actions">
                    if props.signed_in {
                        <Link<AppRoute> to={AppRoute::Lobby} classes="btn btn-primary btn-large">
                            {"Enter the lobby"}
                        </Link<AppRoute>>
                        <Link<AppRoute> to={AppRoute::Profile} classes="btn btn-secondary btn-large">
                            {"Your profile"}
                        </Link<AppRoute>>
                    } else {
                        if !registration_closed {
                            <Link<AppRoute> to={AppRoute::Register} classes="btn btn-primary btn-large">
                                {"Create account"}
                            </Link<AppRoute>>
                        }
                        <Link<AppRoute> to={AppRoute::Login} classes="btn btn-secondary btn-large">
                            {"Sign in"}
                        </Link<AppRoute>>
                    }
                </div>
                if registration_closed && !props.signed_in {
                    <p class="hero-note" id="home-registration-closed" role="status">
                        {crate::services::status_service::explain("REGISTRATION_CLOSED").unwrap_or_default()}
                    </p>
                }
                <p class="hero-note">
                    {"Play chips only. New to the game? "}
                    <Link<AppRoute> to={AppRoute::Rules}>{"Read the rules"}</Link<AppRoute>>
                    {"."}
                </p>
            </section>

            <section class="features-section" aria-labelledby="how-it-works">
                <h2 id="how-it-works">{"How it works"}</h2>
                <ol class="features-grid">
                    <li class="feature-card">
                        <h3>{"1. Create an account"}</h3>
                        <p>{"Pick a username and you get a bankroll of play chips. No real money is involved."}</p>
                    </li>
                    <li class="feature-card">
                        <h3>{"2. Open a table"}</h3>
                        <p>{"Choose the blinds, buy-in range and number of seats, or make the table private with a password."}</p>
                    </li>
                    <li class="feature-card">
                        <h3>{"3. Invite your friends"}</h3>
                        <p>{"Send them the table's invite link or ID. They open the link, or paste the ID into \"Join by ID\" in their lobby."}</p>
                    </li>
                    <li class="feature-card">
                        <h3>{"4. Play"}</h3>
                        <p>{"Cards, bets and chat arrive live over a WebSocket connection, on desktop or phone."}</p>
                    </li>
                </ol>
            </section>
        </div>
    }
}

#[function_component(NotFoundPage)]
pub fn not_found_page() -> Html {
    let path = web_sys::window()
        .and_then(|window| window.location().pathname().ok())
        .unwrap_or_default();
    html! {
        <div class="not-found-page">
            <p class="not-found-code" aria-hidden="true">{"404"}</p>
            <h1>{"Page not found"}</h1>
            <p class="not-found-text">
                {"There is nothing at "}<code>{path}</code>
                {". The link may be mistyped or out of date."}
            </p>
            <div class="hero-actions">
                <Link<AppRoute> to={AppRoute::Lobby} classes="btn btn-primary">{"Go to the lobby"}</Link<AppRoute>>
                <Link<AppRoute> to={AppRoute::Home} classes="btn btn-secondary">{"Home"}</Link<AppRoute>>
            </div>
        </div>
    }
}

#[function_component(RulesPage)]
pub fn rules_page() -> Html {
    let rankings: [(&str, &str, &str); 10] = [
        ("Royal flush", "A K Q J 10, all of one suit", "A♠ K♠ Q♠ J♠ 10♠"),
        ("Straight flush", "Five cards in sequence, all of one suit", "9♥ 8♥ 7♥ 6♥ 5♥"),
        ("Four of a kind", "Four cards of the same rank", "Q♣ Q♦ Q♥ Q♠ 4♦"),
        ("Full house", "Three of a kind plus a pair", "J♠ J♥ J♦ 8♣ 8♠"),
        ("Flush", "Five cards of one suit, not in sequence", "A♦ J♦ 8♦ 6♦ 2♦"),
        ("Straight", "Five cards in sequence, mixed suits", "10♠ 9♦ 8♥ 7♣ 6♠"),
        ("Three of a kind", "Three cards of the same rank", "7♠ 7♦ 7♣ K♥ 3♠"),
        ("Two pair", "Two different pairs", "A♣ A♦ 9♠ 9♥ 5♦"),
        ("One pair", "Two cards of the same rank", "K♠ K♥ 10♦ 6♣ 2♠"),
        ("High card", "None of the above; the highest card plays", "A♥ J♣ 8♠ 5♦ 3♣"),
    ];

    html! {
        <article class="doc-page">
            <h1>{"Texas Hold'em rules"}</h1>
            <p class="doc-lead">
                {"Each player gets two private cards and shares five community cards. \
                  The best five-card hand made from those seven wins the pot, and so does \
                  anyone who gets every other player to fold."}
            </p>

            <section>
                <h2>{"A hand, step by step"}</h2>
                <ol class="doc-steps">
                    <li>
                        <strong>{"Blinds. "}</strong>
                        {"The dealer button moves one seat clockwise each hand. The player to its \
                          left posts the small blind and the next player posts the big blind, so \
                          there is always something to play for. With two players, the button posts \
                          the small blind."}
                    </li>
                    <li>
                        <strong>{"Pre-flop. "}</strong>
                        {"Everyone receives two hole cards, face down. Betting starts with the player \
                          to the left of the big blind."}
                    </li>
                    <li>
                        <strong>{"Flop. "}</strong>
                        {"Three community cards are dealt face up, followed by a betting round that \
                          starts with the first active player to the left of the button."}
                    </li>
                    <li>
                        <strong>{"Turn. "}</strong>
                        {"A fourth community card, and another betting round."}
                    </li>
                    <li>
                        <strong>{"River. "}</strong>
                        {"The fifth and last community card, and the final betting round."}
                    </li>
                    <li>
                        <strong>{"Showdown. "}</strong>
                        {"If two or more players remain, they show their cards and the best \
                          five-card hand takes the pot. Equal hands split it."}
                    </li>
                </ol>
            </section>

            <section>
                <h2>{"Your options when it is your turn"}</h2>
                <dl class="doc-terms">
                    <dt>{"Fold"}</dt>
                    <dd>{"Give up your cards and any chips you have put in this hand."}</dd>
                    <dt>{"Check"}</dt>
                    <dd>{"Pass the action on without betting. Only possible when nobody has bet in this round."}</dd>
                    <dt>{"Call"}</dt>
                    <dd>{"Match the current bet to stay in the hand."}</dd>
                    <dt>{"Bet"}</dt>
                    <dd>{"Put in the first chips of a betting round. The minimum is one big blind."}</dd>
                    <dt>{"Raise"}</dt>
                    <dd>{"Increase the current bet. A raise must be at least as large as the previous bet or raise in that round."}</dd>
                    <dt>{"All-in"}</dt>
                    <dd>{"Bet every chip you have at the table. You can only win, from each opponent, as much as you put in yourself."}</dd>
                </dl>
                <p>
                    {"Tables here are no-limit: at any turn you may bet any amount from the minimum up to your whole stack. \
                      A betting round ends when every player still in the hand has put in the same amount or is all-in."}
                </p>
            </section>

            <section>
                <h2>{"Hand rankings, strongest first"}</h2>
                <div class="doc-table-wrap">
                    <table class="doc-table">
                        <thead>
                            <tr>
                                <th scope="col">{"Hand"}</th>
                                <th scope="col">{"What it is"}</th>
                                <th scope="col">{"Example"}</th>
                            </tr>
                        </thead>
                        <tbody>
                            { for rankings.iter().map(|(name, what, example)| html! {
                                <tr>
                                    <th scope="row">{*name}</th>
                                    <td>{*what}</td>
                                    <td class="doc-cards">{*example}</td>
                                </tr>
                            }) }
                        </tbody>
                    </table>
                </div>
                <p>
                    {"Suits are never ranked against each other. When two players hold the same kind of hand, \
                      the higher cards win: a pair of kings beats a pair of tens, and if the pairs match, \
                      the highest side card (the kicker) decides. The ace is high, but can also be the low card in the straight 5-4-3-2-A."}
                </p>
            </section>

            <p class="doc-footer-link">
                <Link<AppRoute> to={AppRoute::Help}>{"How to use Primo Poker"}</Link<AppRoute>>
            </p>
        </article>
    }
}

#[function_component(HelpPage)]
pub fn help_page() -> Html {
    html! {
        <article class="doc-page">
            <h1>{"Help"}</h1>
            <p class="doc-lead">{"How to get to a table and what to expect when you are there."}</p>

            <section>
                <h2>{"Accounts"}</h2>
                <ul>
                    <li>{format!(
                        "Usernames are {} to {} characters: letters, numbers, underscores and hyphens. A password needs {}, and may not contain \"password\", \"12345678\", \"qwerty\" or \"admin\".",
                        USERNAME_MIN, USERNAME_MAX, STRONG_PASSWORD_HINT
                    )}</li>
                    <li>{"You can sign in with your username or your email address. Usernames are case-sensitive."}</li>
                    <li>{"Tick \"Remember me\" to stay signed in on this device after closing the browser. Without it, the session ends when you close the tab."}</li>
                    <li>{"You stay signed in while you keep playing: the session is renewed in the background. If it can no longer be renewed you are asked to sign in again and then returned to where you were."}</li>
                    <li>{"Keep your password somewhere safe."}</li>
                    <li>{"Registration can be open, by invitation or closed. When it is by invitation, the Create account form asks for your invitation code: 32 characters, the digits 0 to 9 and the letters a to f. Paste it exactly as you received it. A code that is mistyped, expired, withdrawn or used up gets the same answer, so ask whoever invited you for a new one. When registration is open the code is optional, and one that cannot be used does not stop you: the account is created and the code simply adds nothing. When it is closed the form is not offered, and signing in and password recovery still work. There is also a daily limit on new accounts, which resets at midnight UTC."}</li>
                </ul>
            </section>

            <section>
                <h2 id="service-notices">{"Maintenance and service notices"}</h2>
                <ul>
                    <li>{"A coloured bar under the top of every page announces maintenance before it starts, with a countdown and the staff's message, and stays while it runs with the time it should end. The times come from the server's clock, not your device's."}</li>
                    <li>{"During maintenance no new seats, games, registrations or chip movements are started and chat is paused. A hand in play is always finished first: the action clock, the result and the settlement stay on screen. Then a cash table settles and your chips go back to your wallet; a tournament keeps your entry and carries on after the maintenance."}</li>
                    <li>{"\"Chip movements are suspended\" means deposits, chip removal and new buy-ins are paused for everyone. Your balance is safe and still shown. To take chips off a table during a suspension, leave the table."}</li>
                    <li>{"Single features can be switched off for a while: creating tables, tournaments, deposits, transfers or chat. The control is then disabled with a note saying so. If you were refused while this page still offered something, it reads the current state again; nothing involving chips is ever repeated by itself afterwards, so check your balance and do it again yourself if you still want to."}</li>
                    <li>{"When every player place is taken you are asked to wait until a seated player leaves. No chips are taken for a seat you did not get."}</li>
                </ul>
            </section>

            <section>
                <h2>{"Playing with friends"}</h2>
                <ol>
                    <li>{"In the lobby, create a table and choose blinds, buy-in range and seats."}</li>
                    <li>{"Pick your buy-in and take a seat."}</li>
                    <li>{"Send your friends the table's invite link, or its ID (the last part of the table's address). They open the link, or paste the ID into \"Join by ID\" in their lobby. Anyone who is not signed in is asked to sign in first and then taken to the table."}</li>
                    <li>{"A hand is dealt automatically as soon as two players are seated, and the next one follows shortly after each hand ends."}</li>
                    <li>{"At the end of a hand the winner is announced and the pot is added to their stack."}</li>
                </ol>
                <p>{"The lobby lists public tables, so your friends can also find your table there. Private tables are reached by invite link or ID."}</p>
                <p id="lobby-listing">{"By default the lobby shows live tables: those where somebody is seated. Tick \"Include empty tables\" to see empty ones too; an empty table that nobody uses leaves the list after about ten minutes, but its link and ID keep working. You can search by table name, hide full tables, filter by stakes and by game (Hold'em or Omaha) and sort; \"Show more\" loads the next 30. Quick Seat only seats you where players already sit: when there is no match it offers to queue with the same settings or to create a table."}</p>
                <p>{"Players you meet can be added as friends from the lobby. Friend requests you receive appear there too."}</p>
            </section>

            <section>
                <h2>{"Chips"}</h2>
                <ul>
                    <li>{"All chips are play chips. They cannot be bought, sold or cashed out for money."}</li>
                    <li>{"The chips you can play with are shown next to your name at the top of every page. Chips reserved for a seat or a tournament entry are not included; your profile shows available, reserved and total chips, and your transactions. Each transaction names its table or tournament and shows the chips available afterwards, with the reserved and total amounts when some were reserved. Transactions from before the server kept that split show one total that includes reserved chips."}</li>
                    <li>{"On your profile you can add chips to your bankroll or remove them. The server limits how many chips can be moved in a day. Adding chips can be switched off, and both are paused during maintenance or while chip movements are suspended; the buttons are then disabled and a note says why."}</li>
                </ul>
            </section>

            <section>
                <h2>{"Your profile"}</h2>
                <ul>
                    <li>{"Your display name, a short bio, a country, a picture and whether other players may view your profile are set on the profile page and stored with your account."}</li>
                    <li>{"The country is a two-letter ISO code such as US, GB or DE. The picture is the web address of an image (uploading a file is not possible); if it cannot be loaded your initial is shown instead. Empty either field and save to remove it."}</li>
                    <li>{"A private profile cannot be opened by other players. At the table everyone sees your username."}</li>
                </ul>
            </section>

            <section>
                <h2 id="tournaments">{"Tournaments"}</h2>
                <ul>
                    <li>{"Open Tournaments in the navigation to see events that are registering, running or finished, or to create your own. Everyone pays the same buy-in once and starts with that many chips; there are no rebuys, late entries or early cash-outs. Play goes on until one player has all the chips, and the prize pool is shared as the organiser set it."}</li>
                    <li>{"Registering reserves the buy-in from your bankroll. You get it back if you unregister before the start or the tournament is cancelled; prizes are paid into your bankroll when it ends."}</li>
                    <li>{"An on-demand tournament starts when it is full, or when its organiser starts it once enough players have registered; if it has not started after 30 minutes it is cancelled and refunded. A scheduled tournament starts by itself at its start time if enough players are in, and refunds everyone otherwise."}</li>
                    <li>{"When a scheduled tournament is full you can join its waiting list, unless the list is full too (it holds as many players as the field). If a place opens, the first player in line is registered automatically and the buy-in is taken from their bankroll then, which is why you are asked to agree first."}</li>
                    <li>{"Blinds double every few rounds. With more than one table, players are moved to balance the tables and brought together at a final table; your table page follows you."}</li>
                    <li>{"The organiser can pause registration, remove an entrant (who is refunded), start an on-demand event early and cancel before play. Creating a tournament does not enter the organiser: they register like everyone else."}</li>
                </ul>
            </section>

            <section>
                <h2 id="clubs">{"Clubs"}</h2>
                <ul>
                    <li>{"A club is a private group with its own tables and tournaments. Only its members can see or join those games, and nothing about a club is shown to anyone else. Open Clubs from the menu to see yours."}</li>
                    <li>{"Anyone can create a club (name of 3 to 50 characters, optional description up to 500) and becomes its owner. You can own up to 10 clubs at a time."}</li>
                    <li>{"There are two ways in. A moderator can invite you: the invitation appears under Clubs and in your notifications, and you become a member when you accept. Or someone gives you the club's join code: paste it under Clubs to ask to join, and a moderator of the club approves or rejects the request. A code alone never makes you a member. You can withdraw a request or decline an invitation."}</li>
                    <li>{"Roles: members play, can leave, and can report the club to Primo Poker staff (the report is private; up to 10 in 24 hours). Moderators also invite, approve and reject requests, remove and ban members, lift bans and see the club's history (the latest 100 actions). Managers also create and close the club's games, change its name and description, see and replace the join code, and send announcements to all members. The owner also assigns roles, can hand the club to another member (the former owner becomes a manager) and can archive it."}</li>
                    <li>{"The join code is shown only to managers and the owner, hidden until they choose to show it. Replacing it makes the old code useless at once. Treat it like a password: send it privately."}</li>
                    <li>{"Leaving, being removed or being banned ends your access to the club's games at once. Chips you have at one of its cash tables return to your bankroll through the normal settlement, and entries to events that have not started are released. A banned player cannot ask to join or be invited until a moderator lifts the ban."}</li>
                    <li>{"The owner cannot leave without first making another member the owner. Archiving a club is permanent and is refused while any of its games is still open."}</li>
                    <li>{"Club standings count only that club's games: cash hands played and won, the cash result, tournaments played and won, prizes, and the tournament result (prizes minus buy-ins). Net chips is the cash result plus the tournament result. Club games do not count towards the public rankings."}</li>
                    <li>{"Staff can suspend a club. Its games are then closed and its page is unavailable to everyone until staff restore it."}</li>
                    <li>{"If you are removed or banned, the club is archived, or your role changes while its page is open, the page updates by itself: what you may no longer see is cleared at once."}</li>
                    <li>{"Club changes are limited to 30 a minute per player. If a change is refused because the club changed in the meantime, the page is read again and you can retry."}</li>
                </ul>
            </section>

            <section>
                <h2>{"Hand history and statistics"}</h2>
                <ul>
                    <li>{"\"Hands\" at the top of the page lists every completed hand you were dealt in over the last 90 days, newest first, with your result. Open a hand to see the board, the betting round by round, the pots and the hands shown at showdown. Cards that were never shown are not recorded."}</li>
                    <li>{"Each hand names the table or tournament and the players in seat order, and shows what each blind actually posted (a short stack may post less than the blind). The list can be narrowed to cash games or tournaments, and to Hold'em or Omaha; the server does the narrowing, so the list shows every matching hand of the last 90 days, a page at a time."}</li>
                    <li>{"Hands recorded before the server kept names and blind posts may show a player as a short ID and do not say how much each blind posted."}</li>
                    <li>{"Actions marked \"(automatic)\" were made by the server when a player's time ran out."}</li>
                    <li>{"Your profile shows statistics by period and by kind of game. Win rate is big blinds won per 100 hands. Tournament prizes are listed separately from net winnings."}</li>
                </ul>
            </section>

            <section>
                <h2 id="replay">{"Hand replay and equity"}</h2>
                <ul>
                    <li>{"\"Replay\" on a row of your hands list, or \"Replay this hand\" on a hand's page, plays the hand back action by action: who acted, what it added, the stacks and the pot before and after, and the board as it stood. You can replay completed hands of the last 90 days that you were dealt into, in cash games, tournaments and clubs."}</li>
                    <li>{"A replay is private to you. It shows your own cards, and no one else's unless they were shown at showdown, and then only at the end. Another player who opens the same address sees \"not available\", and so does someone who only watched or waited at the table. The replay is kept only while its page is open: it is not saved in the browser, and it is cleared when you sign out."}</li>
                    <li>{"A hand that has just finished can take a moment to become available; the page checks once more by itself. A hand still in progress cannot be replayed."}</li>
                    <li>{"Stacks start from what each player had before the blinds, less what each blind actually posted. Older hands may lack starting stacks, seat numbers, blind amounts or your cards. What was not recorded is shown as a dash; it is never filled in with a guess."}</li>
                    <li>{"Very long hands are recorded up to a limit. The replay then says that actions are missing and goes on to the result, which always includes every action."}</li>
                    <li>{"At one of your own decisions you can ask for your equity: your share of one showdown played out from that point against random cards, with the board completed at random. On the river against one opponent in Hold'em every possible opposing hand is counted and the figure is exact; otherwise it is an estimate from several thousand random deals, shown to one decimal at most."}</li>
                    <li>{"Equity does not use the cards your opponents actually held or how they play, and it does not account for later betting, players folding, side pots or tournament payouts. The call price shown beside it is the cost of calling as a share of the pot you would be contesting. The two are shown side by side for you to weigh; the page does not say whether a decision was right."}</li>
                    <li>{"Decisions the server made for you when your time ran out, and other players' decisions, have no equity. If your cards were not recorded for a hand, equity is unavailable for it and the replay still works."}</li>
                </ul>
            </section>

            <section>
                <h2 id="statistics">{"Detailed statistics"}</h2>
                <ul>
                    <li>{"\"Statistics\" at the top of the page shows how you played over up to the last 90 days: results, betting habits by position and by street, and a trend. Only you can see it; there is no way to look up another player."}</li>
                    <li>{"Choose cash games or tournaments (they are never mixed), Hold'em, Omaha or both, and which games count: games outside clubs, club games only, or all of them. Choose the last 7, 30 or 90 days, or your own start and end dates. All dates are UTC, so a day can start and end at a different hour than yours. The filters are part of the page address, so reloading or bookmarking it shows the same view."}</li>
                    <li>{"Every rate is shown with the count it is based on. A dash means there was nothing to measure, for example no showdowns yet; 0 means it was measured and came to zero. With few hands the figures swing widely."}</li>
                    <li>{"Net chips is what you won minus what you put in; bets returned uncalled count neither way. Net big blinds divides each hand's result by its big blind, so different stakes compare, and big blinds per 100 hands is that result per hundred hands. For tournaments these are playing chips only, not entry fees or prizes."}</li>
                    <li>{"VPIP is the share of hands in which you chose to put chips in before the flop (posting a blind does not count). PFR is the share in which you raised before the flop. Both are counted over hands with a complete action record; the page says so when that is fewer than the hands you played."}</li>
                    <li>{"Aggression factor is your bets and raises divided by your calls after the flop: a ratio, not a percentage. Aggression frequency is the share of your bets, raises, calls and folds after the flop that were a bet or a raise. Went to showdown is the share of flops you saw that reached a showdown; won at showdown is the share of those showdowns you won."}</li>
                    <li>{"Positions are listed in table order: the button (BTN), the blinds (SB, BB), then under the gun (UTG) around to the lojack (LJ), hijack (HJ) and cutoff (CO). Heads-up, the button is also the small blind (BTN/SB). \"Unknown\" is for hands whose seat layout was not recorded."}</li>
                    <li>{"The trend is a running total, in big blinds or chips, by day, by week (Monday to Sunday) or by month. Focus the chart and use the arrow keys to read each period, or open the table under it for the same numbers. Grouping changes only the trend."}</li>
                    <li>{"The page updates itself after a hand you played is settled. If the server is still preparing your report it says so and checks again by itself."}</li>
                </ul>
            </section>

            <section>
                <h2 id="support">{"Support, reports and appeals"}</h2>
                <ul>
                    <li>{"\"Support\" at the top of the page lists your cases. Use New case to ask for help, report another player or appeal a decision. Staff answer in the case; you can reply there, and reopen a case after it was resolved."}</li>
                    <li>{"Feedback (at the bottom of every page, and on the Support page) is for telling the team what is broken, what could be better or how playing here feels. Choose the kind and the part of the game, add a rating from 1 to 5 if you like, and write a subject and a message of up to 2,000 characters. Only what you write is sent: no cards, table details, device details or logs are attached. Each feedback opens a support conversation where staff can answer, and counts towards the limit of 10 cases in 24 hours. If no answer comes back when you send it, the page looks at your cases first and only offers to send again when it is sure the feedback did not arrive. An unsent text is kept while you stay signed in and is gone when you sign out."}</li>
                    <li>{"A report needs the player it is about: start it from that player's profile, or from the table. The player is not told who reported them. You can open up to 10 cases in 24 hours."}</li>
                    <li>{"If your account is suspended or banned you cannot sign in: with the right password, the sign-in page says which of the two applies and when it ends, or that it lasts until staff lift it. Use \"Send an appeal\" there: it asks for your username or email and your password with the appeal, signs nobody in and does not store the password. Keep the appeal reference it shows; you need it to read the answer later."}</li>
                </ul>
            </section>

            <section>
                <h2 id="security">{"Account security and email"}</h2>
                <ul>
                    <li>{"Your profile lists where you are signed in. You can sign out one session, all the others, or everywhere. Each session shows the browser and kind of device it reported when it signed in. That is a hint, not proof: it is easy to fake, and older sessions have none."}</li>
                    <li>{"A recovery key lets you set a new password without email. It is shown once when you issue it, replaces any earlier key, and stops working once it is used or the password is reset. Store it offline."}</li>
                    <li>{"Verify your email address on the profile to receive password reset codes by email. Codes work for 15 minutes, and a new one can be requested after a minute."}</li>
                    <li>{"Forgot your password? From the sign-in page, ask for a reset code (sent only to a verified address) or use your recovery key. A new password follows the same rule as at registration: 8 to 128 characters with an upper-case letter, a lower-case letter, a digit and a punctuation mark. Resetting signs out every device and cancels the recovery key, so issue a new one afterwards."}</li>
                    <li>{"Two optional emails can be turned on in your profile once the address is verified: a note when staff reply to a case, and a reminder before a scheduled tournament you entered. Both are off by default."}</li>
                </ul>
            </section>

            <section>
                <h2 id="leagues">{"Club leagues"}</h2>
                <ul>
                    <li>{"A club's owner and managers can run a league: a series of tournaments on a fixed schedule (weekly, every two weeks or monthly), played as seasons. Each season has a calendar of games, and the club page lists the seasons under the club's games."}</li>
                    <li>{"A league game is an ordinary club tournament. It is published up to seven days before it starts; from then on you register on its tournament page like for any other tournament, and nobody is entered automatically. Buy-ins and prizes are play chips from your bankroll, as always."}</li>
                    <li>{"Finishing a league game earns points for the season's standings: points for taking part, a bonus by finishing place and, if the season is set up that way, a bonus for each opponent you outlasted. The season page states its rules. Cancelled and missed games score nothing."}</li>
                    <li>{"Points only rank the season. They are not chips and have no value. Standings are ordered by points, then wins, then prize chips won."}</li>
                    <li>{"The schedule is a clock time in the league's own time zone; start times are also shown in your local time. When clocks change, the game keeps its local time."}</li>
                    <li>{"Managers can pause a season (no new games are published; games already published go ahead), resume it, and finalize it once every published game is finished or cancelled. Finalizing freezes the standings and names the champion; it cannot be undone. A finalized season can be archived as history."}</li>
                    <li>{"The notice that a league game was scheduled opens that tournament. League games count toward the league badges on your Progress page."}</li>
                </ul>
            </section>

            <section>
                <h2 id="progress">{"Levels and badges"}</h2>
                <ul>
                    <li>{"Playing earns experience (XP), and experience raises your level. Completing a cash hand, winning or sharing a pot, finishing a tournament, finishing it with a prize and winning it each add experience; the Progress page lists the exact amounts and how much the next level takes."}</li>
                    <li>{"Experience, levels and badges are for fun only. They are not chips, cannot be exchanged for anything, and change nothing about any game, prize or leaderboard."}</li>
                    <li>{"Badges mark milestones in cash games, tournaments and club leagues, and levels reached. Each comes in one of four rarities, written next to it: common, rare, epic or legendary. The Progress page shows every badge, how far along you are with the ones still locked, and the next milestone in each line of play."}</li>
                    <li>{"Play from before progress was tracked counts too. A badge earned that way says \"Earned before tracking began\" and has no date."}</li>
                    <li>{"You can feature a few of the badges you have earned on your public profile, in the order you choose, from the Progress page or your profile. Only earned badges can be featured, and you need to have saved your profile first. Other players see them only while your profile is public."}</li>
                    <li>{"A new level or badge is added to your notifications and pops up briefly. You can turn these notices off on your profile under Notifications in the app; your progress is counted either way."}</li>
                </ul>
            </section>

            <section>
                <h2 id="challenges">{"Challenges, titles and frames"}</h2>
                <ul>
                    <li>{"Challenges are small goals for each day, each week and each season, such as finishing a cash hand or a tournament. Find them under \"See challenges\" on the Progress page. Each shows how far along you are and how long the period still runs."}</li>
                    <li>{"All periods start at 00:00 UTC, so a day can begin and end at a different hour than yours. Weeks begin on Monday. Seasons are calendar quarters, beginning on 1 January, 1 April, 1 July and 1 October. Club leagues keep their own calendars."}</li>
                    <li>{"A cash hand counts for every player dealt in when it is settled, in private and club games too. Winning a share of a pot counts once per hand however many side pots there were. A tournament counts for every entrant when it finishes; tournament hands are not cash hands. Registering, waiting, watching, or a cancelled event counts for nothing. A day counts as played when you finish a cash hand or a tournament on that UTC date."}</li>
                    <li>{"The first time you complete a challenge you earn its reward: a title, which is a line of text shown with your name, or a frame, which is a coloured ring around your avatar. Rewards arrive by themselves; there is nothing to claim. A challenge can be completed once per period and starts again in the next one; what you have earned stays."}</li>
                    <li>{"Every completion also adds one star, even when you already own the reward. Stars are a permanent tally and nothing more. They cannot be spent, bought or given to anyone, and they change nothing about chips, experience, buy-ins, winnings, standings or who you are seated with. Reaching 10, 30 and 100 stars earns three more rewards."}</li>
                    <li>{"Under \"Titles and frames\" on your profile you choose one title and one frame to wear, or none. They are part of your public profile, so you need to have saved one, and other players see them only while your profile is public. Titles and frames are for show: they have no effect on any game."}</li>
                    <li>{"You are told when you complete a challenge or earn a reward the same way as for levels and badges, and the same notification setting and quiet hours apply. If a notification is missed, the challenges page is still right: it always shows what the server has recorded."}</li>
                </ul>
            </section>

            <section>
                <h2 id="activity">{"Activity, weekly goal and recaps"}</h2>
                <ul>
                    <li>{"The Activity page (linked from the Progress page and from the lobby) shows the last 28 days, this week next to last week, and your streak of days in a row. It is private: nobody else can see it, and it says nothing about any other player."}</li>
                    <li>{"A day counts once you were dealt into a hand that was completed, in any cash game or tournament, private and club games included. Sitting down, watching or signing in does not count. Days are UTC dates and weeks run from Monday to Sunday, so a day can begin and end at a different hour than yours."}</li>
                    <li>{"While the page is on screen it reads your activity again shortly after a hand finishes at a table you have open, and when you come back to the app. A hand can take a moment to be counted, so the page looks once more a few seconds later."}</li>
                    <li>{"If you have not played today yet, your streak stays as it is until midnight UTC. Missing a day costs nothing: activity never changes chips, prizes, experience, cosmetics or rankings."}</li>
                    <li>{"You can set a weekly goal of 1 to 7 days, or none. Changing it re-counts the current week straight away, including days already played."}</li>
                    <li>{"\"Save a recap\" puts a summary of today and the six days before into your notifications. One is kept per week; saving again that week shows the first one. It needs at least one completed hand in those seven days, and progress notifications must be switched on."}</li>
                    <li>{"You can also ask for a recap each Monday of the week before. A week without a hand is skipped, it can arrive a little after midnight UTC, and it is never an email. The two choices are separate: saving a recap does not switch the weekly one on. Switching progress notifications off stops new recaps."}</li>
                    <li>{"The page may suggest where to go next, such as the lobby, your hands or your challenges. It is only a link: nothing is ever joined, bought or bet for you."}</li>
                </ul>
            </section>

            <section>
                <h2 id="rankings">{"Rankings and seasons"}</h2>
                <ul>
                    <li>{"Rankings give you a rating for public games in each calendar quarter, on two ladders: cash games and tournaments. Everyone starts each season from the same rating. The Rankings page shows the rules, the tiers and the numbers needed to qualify exactly as the server sets them."}</li>
                    <li>{"Only settled public games count. Private, password-protected and club games do not, and neither does joining, watching, registering or a cancelled tournament. A tournament counts in the quarter it finishes in, and its hands do not also count as cash hands."}</li>
                    <li>{"Games are counted per player. A cash hand counts for the players who were dealt into it; if you sit down after the deal, your count starts with the next hand, so two players at the same table can show different numbers of games."}</li>
                    <li>{"Until you qualify your rating is provisional: it is kept, but you have no tier and no place. \"My standing\" shows what is still missing."}</li>
                    <li>{"Your standing is private. Sharing is off at the start of every season and is one choice for both ladders of that season; the page asks you to confirm before anything is shown. Shared means your display name, rating, tier, games counted and place, including results from earlier in the same quarter."}</li>
                    <li>{"Sharing needs a public profile. If yours is private the page says so and points to the profile privacy setting; it never changes that for you. If you share and later make your profile private, nothing is shown until it is public again."}</li>
                    <li>{"You can stop sharing at any time, also after the season has ended. Once a quarter is over you cannot start sharing it any more. Your own final place stays visible to you."}</li>
                    <li>{"Equal ratings share a place. For 48 hours after a quarter ends late results are still counted; then the season is final, and everyone tied for first is a champion."}</li>
                    <li>{"Rankings never change chips, stakes, seats, who you are matched with, experience, prizes or cosmetics. They are separate from the leaderboards in the lobby, which show long-term statistics, and from club league seasons."}</li>
                </ul>
            </section>

            <section>
                <h2 id="fairness">{"Checking a deal, and disputing a hand"}</h2>
                <ul>
                    <li>{"At the start of every hand the server sends a commitment: a fingerprint of the shuffled deck, fixed before any card is shown. This app keeps the first one it receives for each hand you are dealt into, on this device, and notices if a later message for the same hand carries a different one."}</li>
                    <li>{"After the hand, its replay page can check it. The check runs on your device and sends nothing anywhere: it tests that the cards you were allowed to see belong to the deck that was committed to, and that the pot, side pots and payouts follow from the recorded bets. The result is one of three: \"Visible cards and payout match\", \"Verification unavailable\" or a mismatch."}</li>
                    <li>{"\"Verification unavailable\" is not an alarm. It means there is nothing to compare: the hand is older than this feature, this device did not see the hand start (another device, cleared storage, a late join), or the record is incomplete."}</li>
                    <li>{"What the check cannot tell you: that the shuffle was random, what the hidden cards were, that every player was sent the same thing, or that the recorded actions are the ones really made. A commitment copied from history after the hand proves nothing about when it was made. A match is evidence of consistency, not a guarantee of fairness; a mismatch alone does not show cheating."}</li>
                    <li>{"If something looks wrong, with or without a mismatch, you can ask for a review from the hand's replay page. Say in your own words what you think is wrong (3 to 1,200 characters). Your saved commitment is attached when there is one; your hole cards are never sent with the request. A review is a support case: it appears under Support, counts toward the ten cases a day, and staff answer there. Hands older than 90 days cannot be looked up; use an ordinary support case for those."}</li>
                </ul>
            </section>

            <section>
                <h2 id="invite">{"Inviting friends, and welcome offers"}</h2>
                <ul>
                    <li>{"\"Invite friends\", at the foot of every page, shows your personal link, the offers that are running and your totals. A personal code needs a verified email address; it is yours for good."}</li>
                    <li>{"There are three different codes. An invitation code (32 characters) lets you register while registration is by invitation. A referral code (20 characters) says which player invited you. An offer code names a welcome offer of play chips. A referral or offer code never replaces an invitation code."}</li>
                    <li>{"Opening a friend's link takes you to the registration form with the codes filled in for you to check, correct or remove. They are taken out of the address bar at once, kept only while that form is open in that tab, sent once with the registration, and never stored. If a code is refused, no account is created and the form marks the code at fault (or both, when the two do not work together) for you to correct or clear. They can only be given while an account is created: an existing account cannot add them, and opening a link while signed in does nothing."}</li>
                    <li>{"A personal link on its own only records who invited a player; no chips move. For a reward, share an offer link while an offer is running. If you have used up an offer's rewarded referrals, its link becomes a direct offer link: the new player can still earn the welcome reward, and it no longer names you."}</li>
                    <li>{"Signing up does not reserve a reward. The new player has to verify their email, play the qualifying hands (by default five settled hands at public cash tables against at least two different opponents, with chips put in by choice; hands with the inviter, private rooms, clubs and tournaments do not count) and then claim on the Invite friends page while the offer is still running and has room. The page shows the progress and the exact numbers."}</li>
                    <li>{"The claim is paid once, as play chips, to the new player; an inviter's bonus is paid in the same step and needs no claim. Both appear in the wallet history as adjustments and do not use up the daily deposit allowance. If a reward is \"reserved\" the payment is still on its way: try the claim again or wait, it cannot be paid twice. During maintenance or while chip movements are suspended no reward is paid."}</li>
                    <li>{"One reward per player and per mailbox (variants of the same address count as one). Inviters see counts only, never who signed up."}</li>
                </ul>
            </section>

            <section>
                <h2 id="community">{"Community: friend groups, poker nights and club competitions"}</h2>
                <ul>
                    <li>{"A friend group is a private circle of up to 50 people, made from your accepted friends. Its owner invites people as players or as viewers; a viewer can watch the group's games but cannot sit down. An invitation waits on your Community page until you accept or decline it there: nothing is accepted for you, and an invitation holds no seat and no chips."}</li>
                    <li>{"The owner of a group can start a home game at once or schedule poker nights (one date, or weekly, every two weeks or monthly, up to twelve dates). A night is opened by the owner or a playing member at or after its start; you then join the table and buy in like at any other cash table, and leave the same way."}</li>
                    <li>{"A single night can be moved or cancelled before it opens; the other dates stay. You get a notification that a night changed, and the Community page shows how it stands."}</li>
                    <li>{"Club owners and managers can set up a competition inside their club or challenge another club. A challenge has to be approved by an owner or manager of the other club before it exists. Once the host opens it, a competition is an ordinary sit-and-go tournament that is not in the public list; for two clubs each side has half the places, and a full side is refused. Prizes go to individual players as in any tournament. The team table (points by finishing place) carries no chips."}</li>
                    <li>{"Leaving or being removed from a group, or a block between you and its owner, ends your access, also while you are watching. Chips you have at a table follow the ordinary rules for leaving."}</li>
                    <li>{"Notifications about groups, nights and competitions are hints. The Community page is always the truth about what you are invited to and what is scheduled."}</li>
                </ul>
            </section>

            <section>
                <h2 id="rewards-store">{"Reward points and the rewards store"}</h2>
                <ul>
                    <li>{"Reward points are separate from play chips and are never money. They cannot be bought, transferred or cashed out, and they do not expire. The store takes no payment of any kind."}</li>
                    <li>{"You earn points for the titles and frames you unlock through challenges: each one can be collected once, ever, on the Rewards store page (at the foot of every page). Collecting is a button you press; you keep the title or frame. If the server does not have the reward as unlocked yet, no points are given and the page names the challenge that unlocks it. Staff may also grant points."}</li>
                    <li>{"Points can be redeemed for store frames and titles, a 30-day membership (its own frame and title, which change how you look and nothing about shuffling, seating, payouts or rankings) and tournament tickets. The page always shows the price and asks you to confirm it before any points are spent. An account can hold 24 items; only tickets can be held more than once."}</li>
                    <li>{"An item can be returned for the points it cost within 24 hours, as long as it is not in use, used or expired. A returned or expired frame or title comes off and other players stop seeing it."}</li>
                    <li>{"Store frames and titles are worn like challenge rewards, under Titles and frames on your profile."}</li>
                    <li>{"A tournament ticket covers one entry to a public tournament with a 100-chip buy-in, for 30 days. You choose it yourself when registering; if the ticket cannot be used (it expired, is already in use or is gone, or the tournament does not take tickets) you are not registered and no chips are taken instead. Withdrawing, or a tournament cancelled before play, gives the same ticket back with its original end date. Club and community tournaments and waiting lists do not take tickets."}</li>
                    <li>{"Redeeming and ticket entry can be paused; the page says so. While paused you keep your points and items, can still collect points and can still return items."}</li>
                    <li>{"If a request gets no answer, the page keeps it and lets you send the very same request again or check your points first. It never sends it again by itself, and the same request cannot spend points twice."}</li>
                </ul>
            </section>

            <section>
                <h2 id="notifications">{"Notifications"}</h2>
                <ul>
                    <li>{"The bell at the top lists what happened while you were looking elsewhere: friend requests and their answers, table invitations, a seat opening at a table you asked to watch, a seat offered to you from a waiting list, an offer that lapsed, a move to another table, club invitations, requests, announcements and new club games, tournament reminders and results, new levels and badges, support updates, announcements and security alerts. The number is how many you have not read. Items are kept for 30 days."}</li>
                    <li>{"New items also pop up briefly in a corner while you are signed in. They never take the keyboard, can be closed with the cross, and are held back while it is your turn to act at a table. Everything that pops up is also in the list."}</li>
                    <li>{"A seat offered to you from a waiting list is held for a short time, at most a minute. The notification takes you to the lobby, where you see the amount and accept; chips leave your wallet only when you accept there, never by reading or opening the notification. If the offer has lapsed by the time you look, nothing was taken. These follow the same setting as table invitations: with that switched off you get no alert for an offered seat."}</li>
                    <li>{"An invitation or an open seat is not a reservation. The table is looked at again when you follow the item: if it has closed or filled up in the meantime you are told so, and no chips are held for you."}</li>
                    <li>{"Marking an item read, or everything read, applies to all your tabs and devices at once."}</li>
                    <li>{"On your profile, under Notifications in the app, choose which kinds are delivered and set quiet time (one hour, eight hours or until tomorrow morning). During quiet time nothing pops up and friends' online status is not pushed to you; items are kept and delivered when quiet time ends or you switch it off. Things that only change what you may do (a friend request being withdrawn, your role in a club changing, settings saved on another device) still update the page quietly during quiet time, without a pop-up. Security alerts cannot be turned off. These choices are separate from the optional emails."}</li>
                    <li>{"An account can keep eight tabs or devices connected for live updates. A ninth is told so and tries again by itself every few seconds; until one of the others is closed its list only updates when you open or refresh it."}</li>
                </ul>
            </section>

            <section>
                <h2>{"Current limitations"}</h2>
                <ul>
                    <li>{"A buy-in is taken out of your bankroll when you sit down and your stack is returned to it when you leave. Older servers keep the two separate."}</li>
                    <li>{"If staff suspend or ban an account it is signed out everywhere and its tables close for it. Signing in with the right password then says whether it is a suspension or a ban and when it ends, and links to the appeal form; with a wrong password the answer is the usual one for a wrong password. A muted player can still play; only their chat messages are refused."}</li>
                </ul>
            </section>

            <section>
                <h2>{"Trouble connecting?"}</h2>
                <ul>
                    <li>{"A red bar at the top of the page means the poker server cannot be reached. The page keeps retrying and the bar disappears once the server answers."}</li>
                    <li>{"If a table stops updating, reload the page. You keep your seat and are reconnected."}</li>
                </ul>
            </section>

            <p class="doc-footer-link">
                <Link<AppRoute> to={AppRoute::Rules}>{"Texas Hold'em rules"}</Link<AppRoute>>
            </p>
        </article>
    }
}
