# Primo Poker WebAssembly Client

A modern poker client built with Rust and WebAssembly, using the Yew framework for reactive UI components.

## 🚀 Features

- **WebAssembly Performance**: Built with Rust for near-native performance in the browser
- **Reactive UI**: Powered by Yew framework with component-based architecture
- **Real-time Communication**: WebSocket integration for live poker gameplay
- **Authentication System**: Secure user authentication and session management
- **Professional Design**: Casino-quality visual theme with premium styling
- **Responsive Design**: Mobile-friendly layouts with modern CSS

## 🛠️ Technology Stack

- **Language**: Rust
- **Frontend Framework**: Yew v0.21
- **Build Tool**: Trunk (Cargo, WebAssembly target)
- **Target**: `wasm32-unknown-unknown`
- **Styling**: CSS3 with modern layouts
- **Communication**: WebSockets via gloo-net

## 📋 Prerequisites

- [Rust](https://rustup.rs/) (stable) with the WebAssembly target: `rustup target add wasm32-unknown-unknown`
- [Trunk](https://trunkrs.dev/): `cargo install trunk`

## 🎮 Development

```bash
# run against a local backend (wrangler dev) with live reload on http://127.0.0.1:8080
PRIMO_API_URL=http://127.0.0.1:8787 trunk serve

# production build into dist/ (uses the deployed backend unless PRIMO_API_URL is set)
trunk build --release

# type check only
cargo check --target wasm32-unknown-unknown

# unit tests (pure logic: validation, formatting, error mapping); these run natively
cargo test --lib
```

`index.html` is the Trunk entry point. It copies `styles/` and `assets/` into
the build with `data-trunk rel="copy-dir"` links; `styles/main.css` imports the
other stylesheets. The app is a single-page app, so the host must serve
`index.html` for unknown paths (`/lobby`, `/game/<id>`, ...).

## 🏗️ Project Structure

```
src/
├── lib.rs                 # entry point (mounts the app)
├── app.rs                 # app shell: session state, route guards, server banner
├── config.rs              # API / WebSocket base URL
├── types.rs               # routes and shared types
├── components/
│   ├── common.rs          # header, footer, component gallery widgets
│   ├── auth.rs            # sign-in and registration pages, form field
│   ├── profile.rs         # profile: account, bankroll, transactions
│   ├── progression/       # /progress, badge showcase, badge chips
│   ├── statistics/        # /statistics: filters, figures, tables, SVG trend chart
│   ├── activity.rs        # /activity (private activity board) and `ActivitySummary`
│   ├── challenges.rs      # /challenges, the profile's titles and frames, Progress teaser
│   ├── rankings.rs        # /rankings: seasons, ladders, my standing, sharing
│   ├── referrals.rs       # /invite: referral code, share links, offers, welcome reward claim
│   ├── store.rs           # /store: reward points, offers, items, refunds; `use_economy`
│   ├── cosmetics.rs       # FramedAvatar and TitleText, used wherever a player is shown
│   ├── status.rs          # the service notice bar, `use_status`, `BlockedNote`
│   ├── support/           # /support, cases, /feedback, appeal, password recovery
│   ├── history/           # /hands, /hands/:gameId, /hands/:id/replay (page shell)
│   ├── pages.rs           # home, rules, help, 404
│   ├── lobby/             # lobby
│   ├── game/              # poker table
│   └── demo.rs            # component gallery at /demo (development only, not linked)
├── services/
│   ├── api.rs             # HTTP client, token storage, refresh, session events
│   ├── auth_service.rs    # login, register (invitation codes), profile, wallet
│   ├── engagement_service.rs # /api/engagement: activity board, goal, recaps
│   ├── ranking_service.rs # /api/rankings: seasons, boards, standing, visibility
│   ├── referral_service.rs # /api/referrals, and the referral / offer codes a visitor arrives with
│   ├── economy_service.rs # /api/economy: points, offers, items, tickets, store designs
│   ├── status_service.rs  # launch status: registration mode, feature flags, freeze, maintenance
│   ├── table_service.rs   # tables: create, join, leave, look up
│   ├── protocol.rs        # WebSocket message types
│   └── websocket_service.rs
└── utils/                 # validation and formatting (unit tested)
styles/                    # main.css + page stylesheets
assets/                    # logos and textures
```

## 🔐 Accounts and sessions

- **Sign in / register** against `/api/auth/login` and `/api/auth/register`.
  Client-side validation mirrors the backend: usernames 3-20 characters from
  `[A-Za-z0-9_-]`, an email of the form `name@host.tld`, and the server's
  password rule (8-128 characters with upper case, lower case, a digit and
  one of `!@#$%^&*(),.?":{}|<>`, none of a few common words). Backend errors
  (wrong password, unknown user, duplicate username or email,
  `PASSWORD_POLICY` with the part of the rule that failed) are shown on the
  field they belong to.
- **Launch status** (`services::status_service`, `components/status.rs`):
  `GET /api/status` before registration, `GET /api/players/me/status` once
  signed in (the player's effective feature flags), and `service_status`
  frames from the notification and table sockets (`note_frame`).
  - *Ordering and clock.* A snapshot replaces the known one only with a
    higher `revision`, or the same revision and a later `serverTime`. The
    clock is `serverTime` plus the time passed here since the answer;
    `maintenance()` derives scheduled / active / over from it, so one
    revision goes through all three without another message. A timer
    announces each boundary (`primo-status`) and the status is read again
    just after it, and also on session change, when the notification
    socket connects, after a refusal with a launch code (`rejected`), on
    every frame, and when the tab regains focus during a window or freeze.
  - *Flags.* `feature(Feature)` is true while unknown. A frame carries the
    public flags: signed in, the player's own flags are kept until the
    personal status has been read again, because an invitation group can
    have a feature that is off for everyone else.
  - *One sentence per code.* `explain(code)` covers `INVITE_REQUIRED`,
    `INVITE_INVALID`, `REGISTRATION_CLOSED`, `REGISTRATION_LIMIT`,
    `STATUS_CHANGED`, `PLAYER_CAPACITY`, `FEATURE_DISABLED`,
    `FINANCIAL_FREEZE` and `MAINTENANCE`; `funding_blocked()` and
    `feature_blocked(Feature)` give the reason a control is off.
  - *Notice bar.* Scheduled and active maintenance (countdown, the staff's
    message as plain text) and a financial freeze, in the page flow under
    the header; one compact line on a table page. It hides nothing.
  - *Money.* A refusal with one of these codes re-reads the status and
    nothing else: no wallet write or buy-in is ever replayed when service
    returns.
- **Registration modes**: the form reads the public status first. `invite`
  requires the invitation code, `open` offers it as optional, `closed`
  shows no form (and no "Create account" links), keeping sign-in and
  recovery. A code is exactly 32 lowercase hex characters, checked locally
  (`auth_service::invite_code`); `inviteCode` is left out of the body when
  unused. In `open` mode the server ignores an unusable code (no cohort,
  ordinary registration), so the `INVITE_INVALID` sentence is used only in
  `invite` mode. The code lives in
  the form's memory only: never in an address, storage or a log.
- **Activity** (`/activity`, `components/activity.rs`,
  `services::engagement_service`): the private board from
  `GET /api/engagement` (28 UTC dates, this week and last week, streak,
  goal, suggestion). One board is kept per signed-in account and dropped
  when the session changes; it is read when something on screen shows it
  and again after a settled hand (`primo-progress`, at most every 6 s), on
  return to the foreground and at the next UTC date by the server's clock
  (`serverTime` plus elapsed), never on an interval. Window event
  `primo-activity`. `POST /api/engagement/preferences` always sends both
  `weeklyGoalDays` (1-7 or null) and `weeklyRecap`; `POST
  /api/engagement/recap` sends `{}`. A suggestion is only ever a link.
  `ActivitySummary` (no props) is the one-line version other pages mount
  (Progress page, lobby header). Inbox kind `activity_recap` is worded
  from its `detail` (`startsAt`, `endsAt`, `activeDays`, `hands`,
  `automatic`) and follows the `progression` preference.
- **Rankings** (`/rankings`, `components/rankings.rs`,
  `services::ranking_service`): season selector from
  `GET /api/rankings/seasons` (first season = current), cash and
  tournament ladders, a paged board (`rank` as sent; ties share a place)
  and the player's private standing from `GET /api/rankings/me`. Tier
  names, floors and rule numbers are rendered from the catalog. Sharing
  (`POST /api/rankings/visibility {season, visible}`) is asked for in a
  confirmation step, is never sent by itself, and is not offered while
  the profile is private: the page explains and links to the profile, and
  never changes the privacy setting. Nothing is kept between reads: on
  any failed read (503 included) the board is removed, so no earlier
  names stay on screen.
- **Feedback** (`/feedback`, `components/support/feedback.rs`):
  `POST /api/feedback` with exactly `{category, area, rating?, subject,
  message}`; nothing is attached by the client. Local validation mirrors
  the server (subject 3-100 and message 1-2,000 characters after
  trimming, rating 1-5 or absent). `400 INVALID_FEEDBACK` is bound to
  `error.field` (`body` is a general message), `429 DAILY_CASE_LIMIT`
  shows the wait, success links to the case it opened. When the answer is
  lost (network failure, 5xx) the case list is read first
  (`find_feedback_case`): found means sent, not found offers "Send
  again", unreadable offers only "Check again". The draft is kept in
  memory for the signed-in account and dropped on sign-out.
- **Error details**: `services::api` keeps what an error envelope says
  beyond its message. `api::error_code(&error)` (`None` when the code is
  only the HTTP status), `error_field`, `retry_after_seconds` (the
  `Retry-After` header, else `error.retryAfter`), `error_limit` and
  `error_restriction` read it back from the returned `PokerError`; callers
  classify by code and keep the message text as the fallback.
- **Remember me**: with it the session (tokens and user) is kept in
  localStorage; without it in sessionStorage, so it ends with the tab.
  Registration always remembers.
- **Route guards**: `/lobby`, `/game/:id` and `/profile` need a session and
  otherwise redirect to `/login`, returning to the requested page after
  sign-in (this is what makes a table invite link work for a signed-out
  friend). `/login` and `/register` redirect to the lobby when signed in.
- **Expired tokens**: a 401 on an authenticated call triggers one shared call
  to `/api/auth/refresh` and a retry. If the refresh is refused the session is
  cleared and the guards return the visitor to `/login` with an explanation.
- **Support cases** (`/support`, `/support/new`, `/support/:id`): `GET`/`POST
  /api/cases` and `/api/cases/{id}`. The list reads `pagination` (`hasMore`, `nextOffset`), which the
  server sends next to `data` (`api::get_paged`). A report shows the
  reported player (`target`, named from the public profile). A reply or
  reopen sends the case's current `revision`; on 409 the case is reloaded
  and the draft kept. The daily cap (ten new cases, `DAILY_CASE_LIMIT`) is a 429 whose
  retry time says when the next case can be opened; it is explained as such. Other pages link to
  `/support/new?kind=support|report|appeal&player=<uuid>&name=<username>&game=<uuid>`;
  ids are checked to be UUIDs, the name is only displayed, and the query
  survives the sign-in redirect.
- **Signed-out appeal** (`/appeal`): `POST /api/account/appeal` with the
  username or email (in `username`), the password, and a subject and message, an
  `id` to read, or `id`, `revision` and `message` to reply. No session is
  created. The password stays in the open page's memory; only the username
  and the appeal id are kept, in sessionStorage.
- **Account security** (profile, `#account-security`): sessions from
  `GET /api/account/sessions`, each with the `browser` and `device` it
  reported at sign-in (labelled as a hint; "Unknown" is shown as not
  reported), with revoke one / others / all
  (`POST /api/account/revoke`; ending this browser's session signs it out
  locally without another server call), the offline recovery key
  (`POST /api/account/recovery-key`, shown once, never stored), email
  verification (`/verify`, `/confirm`, 60 s resend countdown) and the two
  optional emails (`GET`/`POST /api/account/notifications`, 409 until the
  address is verified). When `emailRestricted` is set (staging mails only
  approved test mailboxes) the card says codes will not arrive.
  `services::support_service` holds all of these.
- **Notifications** (`services::notification_service`, `components/notifications.rs`,
  `/notifications`): one socket for the whole app at
  `wss://<api>/api/notifications/socket?browser=1`, opened with the subprotocols
  `["primo.notifications.v1", <access token>]` (the token is never in the URL
  or a log). It opens when a player is signed in, stays across pages, and is
  closed with all inbox state cleared when the session ends or the account
  changes. `notification_sync` frames replace the latest page and are
  reconciled by id (only ids above the highest seen raise a toast, never on
  the first load, during quiet time, for a disabled kind or on the inbox
  page). The link counts as live only after the first snapshot of a
  connection. With `browser=1` a refusal is readable: the socket opens for
  one `{"type":"error","payload":{"code","error","retryAfter"?}}` frame and
  closes, and `notification_service::ending` decides from the code first and
  the close code second: `CONNECTION_LIMIT` (4008) shows the limit and
  retries after `retryAfter` seconds (once a minute after three tries);
  `AUTH_REQUIRED` (4001) renews the token once, which signs out when the
  session is over; `TOKEN_EXPIRED` (4003) renews and reconnects;
  `SESSION_REVOKED` (4003) clears the session and goes to sign-in with the
  "ended by the server" notice. A browser can lose the last frame, so a bare
  `4003` only renews the token and an unexplained refused handshake is
  worked out with one ordinary request: neither is read as a ban or a
  password reset. Other losses reconnect with jittered backoff from 500 ms
  to 8 s; `1008` waits a minute. Three silent frames never raise a toast and
  replace the badge with their `unread`: `club_changed {clubId, action}`,
  `friendship_changed {ref}` (also drops that friendship's items from the
  list) and `preferences_changed` (settings are read again; the form on the
  profile follows). The server sends the held items itself when quiet time
  ends or is cleared, so the client no longer asks then; the literal `sync`
  is sent only when the tab becomes visible, at most six times a minute. REST:
  `GET /api/notifications?limit=20[&before=]`, `POST /api/notifications/read`
  (`{ids}` or `{through}`), `GET`/`POST /api/notifications/preferences`
  (always the complete `{inApp:{six categories}, quietUntil}`, plus
  `inApp.progression` when the server sent that member: its switch is shown
  only then, and the member is never sent to a server that did not send it;
  the form is on the profile at `#notification-preferences`). Window events for other parts
  of the app: `primo-presence` (CustomEvent, detail `{playerId, online}`),
  `primo-notify-reconnect` (each connect: re-read `/api/friends`),
  `primo-notify-social` (a friend item arrived or left the list, or
  `friendship_changed`), `primo-friendship` (CustomEvent, detail `{ref}`),
  `primo-club` (CustomEvent, detail `{clubId, action}`; `action` is `inbox`
  when only a club item arrived or left), `primo-matchmaking`
  (CustomEvent, detail `{kind}`, for every silent `matchmaking_changed`
  frame: the lobby reads `GET /api/matchmaking` again; it is permission
  for nothing), `primo-preferences` and `primo-inbox` (the module's own
  UI). `service_status` frames go to `status_service::note_frame`. The
  matchmaking inbox kinds `seat_offered` and `offer_expired` lead to the
  lobby, where an offer is accepted after the amount is confirmed (never
  to the table), and `table_move` leads to the destination table once
  seated. With the "tables" category off the server stores none of them. Items link to `/lobby?panel=friends`,
  `/clubs/:id`,
  `/game/:id` (after looking at the table again), `/tournaments/:id`,
  `/support/:id` and `/profile#account-security`.
- **Clubs** (`services::club_service`, `components/clubs/`, `/clubs`,
  `/clubs/:id`): private groups whose tables and tournaments only members
  see. Every club call carries the bearer token. `GET /api/clubs` lists my
  memberships with `state` `active`, `invited` or `pending`; `POST
  /api/clubs` creates (name 3-50, description up to 500, ten owned at most,
  409 beyond); `POST /api/clubs/join {code}` asks to join and a moderator
  approves. `GET /api/clubs/:id/lobby` is one read for the whole page
  (members with `isOnline`, standings, raw `tables` and `tournaments` for
  `components::lobby::ClubGames`, and by role `requests`, `history` and
  `joinCode`). It answers `404 CLUB_NOT_FOUND` to anyone who is not an
  active member of an active club, so the page then asks the membership
  list why and shows invited / waiting / suspended / not available, never
  the lobby. All changes are `POST /api/clubs/:id/<action>` through
  `club_service::act`: nothing is drawn before the club has been read again;
  `409` re-reads first; `synchronized: false` is reported as saved while an
  open game catches up; `403`, `404`, `429 CLUB_RATE_LIMIT` (30 a minute,
  with the wait) and `429 CLUB_REPORT_LIMIT` (10 a day) get their own
  wording (`club_service::failure_text`). Remove, ban, replacing the code,
  transfer, leave and archive ask for confirmation. The join code is only
  ever pasted into a field and sent in a request body; it is never read
  from or written to a URL, storage or a log, is left out of `Debug`
  output, and is masked on screen until a manager chooses "Show code".
  Inbox kinds `club_invite`, `club_request`, `club_joined`,
  `club_announcement`, `club_game` and `club_seat` (`ref` = club id) link to
  `/clubs/<ref>`. The window event `primo-club` (CustomEvent, detail
  `{clubId, action}`), fired for the socket's `club_changed` frame and when
  a club item arrives or is withdrawn, makes the club list and an open club
  page read again; for an action that can end access (`remove`, `ban`,
  `leave`, `reject`, `decline`, `archive`, `suspend`) the open page is
  cleared before the read. The page also reads again when live updates
  reconnect and when the tab is shown again; it does not poll, so members'
  online state is as fresh as the last read. Coded refusals:
  `CLUB_OWNERSHIP_LIMIT`, `CLUB_GAMES_OPEN`, `CLUB_ROSTER_FULL`. At phone widths the header's page links, with
  "Clubs", sit in a "Menu" disclosure (`#nav-toggle`, `#nav-menu`).
- **Club leagues** (lobby: `services::league_service`,
  `components::lobby::ClubLeagues`, mounted on the club page under the
  games): seasons of scheduled club tournaments with a calendar, standings
  in points (never chips) and, for managers, templates and the season
  controls. A league game is a club tournament: its `club_game` inbox item
  links to `/tournaments/:id` (the item's `detail.tournamentId`, else
  `detail.tableId` when the detail has a `startsAt`; a tournament's room
  carries the tournament's id), while a club cash table or an open seat
  still links to `/clubs/:id`.
- **Progress** (`services::progression_service`, `components/progression/`,
  `/progress`): level, experience and badges. They are decoration only and
  are never shown as chips, value or standing. `GET /api/achievements`
  (public, read once) is the catalog and the rules: experience per event,
  the level step and how many badges a profile may feature all come from
  it, nothing is hard-coded. `GET /api/players/me/progression` is the
  player's level, experience, lifetime counts, every badge with its
  progress, and the next milestone of each metric; the level bar is
  `(xp - levelStartXp) / (nextLevelXp - levelStartXp)`, full when the span
  is zero. A badge is earned when `unlocked` says so, never because a time
  is present: an entry with `imported: true` reads "Earned before tracking
  began" with no date. The showcase (on `/progress` and on the profile)
  sends the whole ordered list with `PUT /api/profiles/me/badges
  {badgeIds}` (`[]` clears); the selection is checked locally first, and
  `INVALID_BADGES`, `BADGE_LOCKED`, `PROFILE_NOT_FOUND` ("create your
  profile first", with a link) and 503 (read progress again, then retry)
  each have their own message. `GET /api/profiles/:playerId/achievements`
  is another player's showcase (`featured_badges_of`; a private profile
  answers an empty list). Inbox items of kind `progression` read "You
  reached level 2. You earned the badge …", link to `/progress`, and obey
  the `inApp.progression` switch. At a game table their toast is left out
  only from 1280 px up (`notification_service::toast_wanted`): there the
  table's own strip is beside the table; narrower, the strip is below the
  table and the toast is kept. The window event `primo-progress` means
  "progress may have changed": it fires for a new `progression` item, after
  a showcase change, on sign-in and sign-out, and when a part of the app
  calls `progression_service::announce()` (the table does after a hand it
  played). Listeners call `my_progression()`, which is shared: concurrent
  callers get one request and an answer younger than 3 s is reused unless
  `announce()` marked it out of date; `latest()` is the kept answer without
  a request. Nothing private is kept past a sign-out or a change of
  account. `BadgeChip`, `BadgeRow` and `Medallion` draw a badge: the server
  sends no art, so each rarity has a simple shape, always next to the name
  and the rarity in words.
- **Advanced statistics** (`services::statistics_service`,
  `components/statistics/`, `/statistics`): the signed-in player's own
  report from `GET /api/players/me/statistics/advanced`. The filters are
  the page's query string in the API's own names (`format`, `gameType`,
  `scope`, `days` or `startDate` + `endDate`, `interval`; defaults are left
  out; `unit=chips` is the page's own and is never sent), so a reload or a
  link shows the same view, and a link survives the sign-in redirect. Dates
  are checked before a request (UTC, end not after today, start within the
  last 90 days, never `days` with `startDate`); a part of the address that
  cannot be used falls back to the default and is named in a notice. The
  page shows the filters and dates the server resolved, every rate next to
  its sample (`null` as a dash, a real zero as 0, the aggression factor as
  a ratio), a note when `trackedHands < handsPlayed`, positions in the
  order the server sends them (from the button round the table, `Unknown`
  last; the client does not sort), the three streets, and the trend as a hand-written inline SVG line
  chart (running total in big blinds or chips, zero line, one tab stop with
  arrow keys, the period read out below it) with the same rows in a table.
  A report with no hands is an empty state. `202` shows "preparing" and
  repeats the identical request after `Retry-After`; `429` waits for
  `Retry-After` and asks once more; `503` retries after 2, 8 and 20 s and
  then leaves a button; `400` names the filter from `error.field`, marks
  its control (a key this client never sends is shown as quoted text) and
  returns to the default view. Basic and advanced statistics share 30
  reads a minute per account. Only the latest request counts (a ticket per request; a filter
  change, leaving the page, a sign-out or another account make older
  answers stale). The report lives in the component only: nothing is
  cached or written to storage. It is read again when `primo-progress`
  fires or the tab is shown, at most once per 10 s. `api::get_with_status`
  gives the status and `Retry-After` of a successful answer. The profile's
  statistics block and its request are unchanged and link here.
- **Password recovery** (`/forgot-password`, `/reset-password`): the same
  confirmation whatever the address; a reset takes the 48-character emailed
  code or recovery key and a password of 8-128 characters with upper case,
  lower case, a digit and one of `!@#$%^&*(),.?":{}|<>`, the same rule as
  registration. A refused code is recognised by `INVALID_OR_EXPIRED_CODE` /
  `INVALID_CODE_FORMAT`, a refused password by `PASSWORD_POLICY` (shown
  under the password field).
- **Staff restrictions**: suspending or banning a player deletes their
  sessions on the server. Every call and the refresh then answer
  `401 Session expired`, and table sockets are told `account_restricted`
  and closed with code 4003 "Account restricted". Signing in with the right
  password answers `403 ACCOUNT_RESTRICTED` with `error.restriction`
  (`{type: "ban" | "suspension", expiresAt}`): the login page then says
  which, until when (or "until staff lift it") and links to `/appeal`; a
  wrong password is still a plain 401. A table hands the same details over
  with `api::account_restricted_with(kind, expires_at)`. The client
  treats a refused refresh whose refresh token has not run out, and a 4003
  close (`api::socket_refused(reason)`: "Account restricted", or "Session
  expired" for a session revoked from the security settings or by a password
  reset), as "ended by the server": the session
  is cleared once (no retry loop) and the login page explains it.
- **Header**: shows the display name and bankroll (`/api/wallet`), refreshed on
  start, on page changes and when the tab regains focus. Anything that stores
  the user (`auth_service::store_user`) updates it immediately. Chip amounts
  carry no currency sign anywhere (`format::money` is the grouped number);
  the header pill shows a chip mark and reads "Bankroll N chips" to screen
  readers, and the profile writes "chips" beside each figure. The chip
  inputs still accept a typed `$` and ignore it.
- **Profile**: username and email can be changed (`PUT /api/players/me`
  stores exactly those two fields). Display name, bio, country, avatar
  address and the public/private flag are stored by the profile service
  (`GET`/`PUT`/`DELETE /api/profiles/me`; the display name is 3-20 letters,
  digits, spaces, `_` or `-`, the bio is at most 500 characters, the country
  must be an assigned ISO 3166-1 alpha-2 code, checked against the same
  249-code list the server uses, and the avatar an http(s) address). An
  emptied country or avatar is sent as `null`, which removes it. The avatar
  is rendered only for http(s) addresses, without a referrer, and falls
  back to the initial when it fails to load. Per-field refusals
  (`error.fields`) are shown under their fields.
  On a backend without `/api/profiles/me` the display name falls back to a
  per-browser setting. Statistics come from `/api/players/:id/statistics`
  (404 `STATS_NOT_FOUND` is shown as "no statistics yet").
- **Wallet**: the bankroll is read from `/api/wallet` (both the older
  `{balance}` and the current `{wallet:{balance}}` shape are understood) and
  the history from `/api/wallet/transactions`. A row's `balance` is the
  spendable amount afterwards when the row has `totalBalance` (then
  `frozenAmount` and the total are shown too); rows without it are older and
  their `balance` is a gross total, labelled as such. Rows are named from
  `tableName` and the `tournament` flag, else from `description`; ids are
  never shown. The profile page adds and
  removes play chips with `POST /api/wallet/deposit` and `/withdraw`
  (`{amount, method: "bank", idempotencyKey}`).
- **Hand history** (`/hands`, `/hands/:gameId`): `GET /api/players/me/hands`
  (pages of 20, "Load more" follows `pagination.nextOffset`) and
  `GET /api/games/{gameId}/history` (400 for a malformed id and 404 for an
  unknown one both show "Hand not available"). Records carry `tableName`,
  `players[]` in seat order with `username` and `seat`, and `blindPosts[]`
  with what was actually posted. Older records lack these: their names then
  come from the signed-in user, names learned in this session, public
  profiles and `GET /api/tables/{tableId}`, with a short id as the last
  resort, and their blind amounts are not guessed. The cash/tournament and Hold'em/Omaha filters are applied
  by the server (`format=`, `gameType=`); the client sends each parameter
  at most once and no others, because the server refuses the whole query
  otherwise.
- **Challenges and cosmetic rewards** (`services::challenge_service`,
  `components/challenges.rs`, `components/cosmetics.rs`, `/challenges`):
  `GET /api/challenges` (public catalog with the current windows),
  `GET /api/players/me/challenges` (the private board: progress, stars,
  next milestone, inventory) and `PUT /api/profiles/me/cosmetics`.
  - *No nav entry.* The header has no room for a ninth link between 721
    and 1100 px; the page is reached from a panel on Progress, from the
    profile's "Titles and frames" card and from the notification.
  - *Rules.* There is no claim step. Stars are shown as a permanent tally,
    never as something to spend or as affecting play. An occurrence is
    keyed by `(id, startsAt)`; progress bars are clamped to 100%; the
    board is the authority and a notification only triggers a re-read.
  - *Refreshing.* `primo-challenges` says the board may have changed; the
    service raises it by itself on `primo-progress` (a settled hand or
    tournament, a progression notice), on a change of account, and callers
    may `announce()`. Concurrent readers share one request.
  - *Rollover.* Countdowns come from the server's `endsAt`. When the first
    window ends the catalog and board are discarded and read again once
    (`Rollover`); if the server still shows the ended window (a fast local
    clock) the page says so and waits for the player, so there is no loop.
  - *Wearing.* `equip(title, frame)` always sends both slots; the page
    changes one and keeps the other (`Equipped::with`). `409
    COSMETIC_LOCKED` changes nothing and re-reads the inventory; `404
    PROFILE_NOT_FOUND` asks the player to save a public profile first.
  - *Display.* `FramedAvatar` and `TitleText` take a worn id or a player
    id. A frame is a ring with a linear gradient between the catalog's two
    colours, which go into a style only if each is strictly `#rrggbb`; the
    catalog's name is the accessible label. An unknown id, a bad colour or
    a missing catalog give the plain appearance, never an error.
  - *Other players.* Tables and lists carry no cosmetic ids, so
    `equipped_of(player_id)` reads a player's public profile at most once
    per session (404 is remembered; another failure gets one retry after a
    minute), answers from memory at once, and raises `primo-cosmetics` when
    it resolves. `note_profile` feeds it from a profile read for another
    reason. Everything private is dropped on sign-out and account change.
  - *Notifications.* A `progression` item may carry
    `detail.challengeCompletions` and `detail.cosmeticIds` next to a level
    and badges: one sentence each in one toast, deduplicated by inbox id.
- **Hand replay and equity** (`services::replay_service`,
  `components/history/replay.rs` for the page, `components/game/replay`
  for the player; `/hands/:id/replay`): `GET /api/games/{gameId}/replay`
  (no query) and `GET /api/games/{gameId}/equity?decision={index}`, both
  for the signed-in player's own completed hands of the last 90 days and
  sharing 30 requests a minute. Entries: "Replay" on the hands list rows
  and "Replay this hand" on the hand page, only for hands the player was
  dealt into.
  - *Privacy.* The replay carries the player's own hole cards. It lives in
    the page component only; the service keeps just the equity figures of
    the open view, in memory. Nothing is written to `localStorage` or
    `sessionStorage`, logged, or put in the address, which carries the
    game id alone. Leaving the page, signing out or another account
    signing in drops it and refuses answers still on their way
    (`ReplayError::Superseded`). Only `hero.cards` are shown as private
    cards; opponents' cards come from `settlement.showdown` and only at
    the end.
  - *Missing values.* Every amount, seat number, opening stack, blind post
    and call figure is an `Option`: older hands lack them and the page
    shows a dash, never a zero or a full blind. Stacks start from
    `openingStack` minus the actual `blindPosts`.
  - *Equity.* One request per selected decision, remembered for the life
    of the view; a decision in flight is not asked for twice, and only the
    decision selected last receives its answer. `monte_carlo` is labelled
    an estimate, `exact` exact, one decimal at most. The call price is
    shown beside it and never turned into advice. `422 CARDS_UNAVAILABLE`
    or `hero.source == "unavailable"` turns equity off; playback goes on.
  - *States.* `404` (in progress, older than 90 days, not this player's
    hand, or not published yet) is retried once after 2.5 s, then shown as
    "not available" with nothing about the hand; `401` offers sign-in;
    `429` counts down `Retry-After` and asks once; `503` leaves a button.
- **Statistics**: `GET /api/players/me/statistics?period=&gameType=` with
  selectors on the profile. `winRate` is BB/100, `tournamentPrizes` is shown
  apart from net `winnings`.
- **Spendable chips**: the header and lobby show wallet `balance - frozen`;
  the profile lists available, reserved and total. `auth_service::forget_wallet()`
  fires the `primo-wallet` window event, on which the shell re-reads the wallet.
- **Server unreachable**: any failed request raises a banner under the header;
  the client retries every 5 seconds and clears it when the server answers.

### Phase 8: deal checks, referrals, community games, reward points

- **Deal verification and hand disputes (8B)**: the table keeps the first
  `dealCommitment` of each hand on the device; the replay page runs the
  backend's verifier locally (no network) and shows *verified*,
  *unavailable* or *mismatch*, and can open a hand dispute
  (`POST /api/cases/hand-dispute`, a support case). Wording never claims
  more than the verifier checks: it cannot attest to the randomness of the
  shuffle, hidden cards, identical delivery to every client or the action
  transcript; a mismatch alone does not establish cheating. Hole cards are
  never sent with a dispute or written to a log.
- **Referrals and campaign rewards (8C)**, `/invite` ("Invite friends", in
  the footer), `referral_service.rs`:
  - `GET /api/referrals` for totals, conditions, offers, enrollment,
    progress and receipt; `POST /api/referrals/code {}` (needs a verified
    mailbox); `POST /api/referrals/claim {}`: one empty request per click,
    never repeated by the client, never for another player. `AWARD_PENDING`
    shows the reserved receipt and a "Try the claim again" button.
  - Share links are the server's relative links resolved against
    `window.location.origin`, and only shown when they are `/?` plus the
    two documented fields with well-formed codes. A link is labelled as a
    referral link, an offer-only link (no personal code yet) or a direct
    offer link (`referralLimitReached`).
  - Arrival: `referral_service::capture_arrival()` runs before the router,
    takes `referralCode` / `campaignCode` out of the query, rewrites the
    address without them (`history.replaceState`) and keeps them in one
    in-memory slot. A signed-out visitor is taken to the registration form
    once, where both codes are shown for review, correction or removal and
    sent only when present. They are dropped on registration, removal,
    any sign-in and reload; never written to storage, logs or analytics. A
    signed-in visitor's codes are dropped at once (a note says so).
    `ATTRIBUTION_INVALID` marks the field named by `error.field`
    (`referralCode` / `campaignCode`), or the pair when no field is given,
    and offers "correct or remove". Invitation-only registration still
    needs `inviteCode`.
- **Community games (8D)**, `/community` (main navigation):
  friend groups with player / viewer invitations, home games and recurring
  poker nights, club competitions and challenges, watch-only viewers at the
  table. Inbox kinds `group_invite`, `poker_night`, `poker_night_changed`,
  `club_challenge`, `club_competition` are hints that lead to `/community`;
  the dashboard is the truth and an item grants nothing.
- **Reward points and the rewards store (8E)**, `/store` ("Rewards store",
  in the footer), `economy_service.rs`:
  - Points are shown apart from chips, without a chip mark or currency
    sign. No payment control exists anywhere; `checkout` is ignored for
    rendering and `enabled: false` / `STORE_PAUSED` disables redemption and
    ticket entry while earning and refunds stay.
  - Earning: each unlocked challenge cosmetic has a "Collect N points"
    button (`POST /api/economy/earn {rewardId}`); nothing is collected
    automatically. `REWARD_LOCKED` names the challenge that unlocks the
    reward; `REWARD_INVALID` takes the id off the list and reads the
    catalog again.
  - Redeeming: the price is confirmed first; the request carries
    `expectedPoints` and one idempotency key per confirmed action. A
    request without an answer is kept with its key: the player can send
    the same request again or check the account first; the client never
    re-sends by itself and blocks new point-moving actions until it is
    settled. Refunds work the same way.
  - Store designs (`styles`, `premiumStyle`) join the choices under
    "Titles and frames" on the profile and are equipped with the same
    `PUT /api/profiles/me/cosmetics` (both slots). `FramedAvatar` and
    `TitleText` draw the store ids too (built-in names and colours for
    other players, the server's own when the account is known); an expired
    design drops out of the choices on the client's clock.
  - Tournament tickets: `economy_service::entry_tickets(force)` gives the
    unexpired `entry-100` items and `enabled`; the tournament page sends
    `{ticketId}` only on the player's explicit choice and never falls back
    to chips. `economy_service::explain` has the sentences for
    `STORE_PAUSED`, `TICKET_UNAVAILABLE` and `TICKET_INELIGIBLE`.
- **8E.1 follow-ups**: the activity board listens for the table's
  `primo-hand-complete` window event and, while it is on screen, reads
  again after 1.5 s and once more 4 s later if the hand is not shown yet;
  the Rankings page says that games are counted per player (a late joiner
  has fewer); "Hands won" falls back to `handsWon / handsPlayed` if a
  report omits `handsWonPercent`.

## 🎨 Visual Design & Branding

The application features a professional casino-quality visual theme:

### Design System:
- **Color Palette**: Rich dark backgrounds with golden accents
- **Typography**: Premium fonts (Playfair Display, Inter, JetBrains Mono)
- **Logo System**: Professional text-based logo with gradient effects
- **Animations**: Smooth transitions with cubic-bezier easing

### Visual Features:
- **Glass Morphism**: Backdrop blur effects with elegant borders
- **Gradient Backgrounds**: Multi-layer gradients with texture overlays
- **Premium Shadows**: Layered shadows for depth and professionalism
- **Interactive Elements**: Hover effects with elevation and glow
- **Responsive Design**: Mobile-first approach with fluid layouts

### Brand Identity:
- **Primary Colors**: Dark slate (#0f172a) with poker green accents
- **Accent Gold**: Professional golden gradient (#fbbf24 → #d97706)
- **Casino Theme**: Poker-themed colors and premium aesthetics
- **Consistency**: Unified visual language across all components

## 🤝 Contributing

1. Fork the repository
2. Create a feature branch (`git checkout -b feature/amazing-feature`)
3. Commit your changes (`git commit -m 'Add some amazing feature'`)
4. Push to the branch (`git push origin feature/amazing-feature`)
5. Open a Pull Request

## 📄 License

MIT, as declared in `Cargo.toml`.

## 📞 Support

For support, please open an issue on GitHub or contact the development team.

---

Built with ❤️ using Rust and WebAssembly

## Backend

The client talks to the Primo Poker serverless backend (Cloudflare Workers,
`AlabamaMike/primoPokerServerlessCF`):

- REST: `/api/auth/*`, `/api/players/me`, `/api/players/:id/statistics`,
  `/api/profiles/*`, `/api/wallet/*`, `/api/lobby/tables`, `/api/tables/*`,
  `/api/friends/*`
- WebSocket: `wss://<host>/ws?token=<access JWT>&tableId=<table id>&browser=1`,
  one socket per table, opened after taking a seat with
  `POST /api/tables/:id/join`. With `browser=1` a fifth connection for one
  player is told `CONNECTION_LIMIT` in an `error` frame and closed with 4008
  (the page says so and tries again after `retryAfter`). `error` frames are
  read by `payload.code` (`CHAT_FILTERED`, `CHAT_RATE_LIMITED` with
  `retryAfter`, `CHAT_MUTED` with `expiresAt`, `SPECTATOR_CHAT_DISABLED`,
  `INVALID_TABLE_NUMBER`, `RESYNC_REQUIRED`), with the message text as the
  fallback. At a tournament the page also uses `tournament_moved`,
  `tournament_eliminated`, and, for someone watching, `spectate_table` /
  `spectator_joined` to follow any table live. `account_restricted` (before
  the 4003 close) carries the restriction's type and expiry to the sign-in
  page.

The API base URL is resolved in this order (see `src/config.rs`):

1. `primo_poker_api_url` in the browser's localStorage
2. `PRIMO_API_URL` at build time, e.g. `PRIMO_API_URL=http://127.0.0.1:8787 trunk serve`
3. `https://primo-poker-server.alabamamike.workers.dev`

What the deployed backend does, as the client relies on it:

- The lobby shows live (occupied) public tables by default, one
  server-filtered page of 30 at a time ("Show more"), with "Include empty
  tables", a table-name search, hide full, stakes, game (Hold'em and Omaha)
  and sort sent as query parameters; table size narrows only the rows
  already loaded. Idle empty tables leave the listing after ten minutes
  (a direct ID still works). Quick Seat needs an occupied table; on
  `NO_MATCH` it offers "Queue with these settings" and "Create a table".
- Public tables are listed in the lobby (`/api/lobby/tables`); private tables
  are reached by invite link or "Join by ID".
- A hand is dealt automatically once two players are seated, and the next one
  follows after each hand. `hand_complete` names the winners and the pot is
  added to their stacks.
- Friends (`/api/friends/*`) and public profiles (`/api/profiles/:id`) are
  available from the lobby.
- Access tokens last an hour and are renewed with `/api/auth/refresh`.

Known backend gaps (December 2026): `POST /api/tables/:id/join` and `/leave`
do not move chips between the wallet and the table, so the bankroll is
unchanged by play; `/api/leaderboards` answers 500; deposits fail with a
generic 500 once roughly 50,000 chips have been added in a day.

The client also runs against older builds of the backend that lack the lobby
listing, friends and profiles: the lobby then shows the tables this browser
has created or joined, and the display name is kept in the browser.

## Deployment

`.github/workflows/deploy-pages.yml` builds the client and publishes it to the
Cloudflare Pages project `primo-poker-client` on every push to `main` (and on
demand from the Actions tab). It needs two repository secrets:

- `CLOUDFLARE_API_TOKEN`: a token with Account > Cloudflare Pages > Edit
- `CLOUDFLARE_ACCOUNT_ID`: the account that owns the Pages project

The build talks to the staging backend unless the repository variable
`PRIMO_API_URL` is set. `_redirects` makes deep links such as
`/tournaments/<id>` load the app on Pages.
