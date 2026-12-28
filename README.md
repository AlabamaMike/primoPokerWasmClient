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
│   ├── pages.rs           # home, rules, help, 404
│   ├── lobby/             # lobby
│   ├── game/              # poker table
│   └── demo.rs            # component gallery at /demo (development only, not linked)
├── services/
│   ├── api.rs             # HTTP client, token storage, refresh, session events
│   ├── auth_service.rs    # login, register, profile, wallet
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
  `[A-Za-z0-9_-]`, an email of the form `name@host.tld`, passwords of at least
  6 characters. Backend errors (wrong password, unknown user, duplicate
  username or email) are shown on the field they belong to.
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
  /api/cases` and `/api/cases/{id}`. The list is a bare array without a
  "has more" marker, so one row more than a page is requested. A reply or
  reopen sends the case's current `revision`; on 409 the case is reloaded
  and the draft kept. The daily cap (ten new cases) is a 429 without a
  cooldown and is explained as such. Other pages link to
  `/support/new?kind=support|report|appeal&player=<uuid>&name=<username>&game=<uuid>`;
  ids are checked to be UUIDs, the name is only displayed, and the query
  survives the sign-in redirect.
- **Signed-out appeal** (`/appeal`): `POST /api/account/appeal` with the
  username (not the email), the password, and a subject and message, an
  `id` to read, or `id`, `revision` and `message` to reply. No session is
  created. The password stays in the open page's memory; only the username
  and the appeal id are kept, in sessionStorage.
- **Account security** (profile, `#account-security`): sessions from
  `GET /api/account/sessions` with revoke one / others / all
  (`POST /api/account/revoke`; ending this browser's session signs it out
  locally without another server call), the offline recovery key
  (`POST /api/account/recovery-key`, shown once, never stored), email
  verification (`/verify`, `/confirm`, 60 s resend countdown) and the two
  optional emails (`GET`/`POST /api/account/notifications`, 409 until the
  address is verified). `services::support_service` holds all of these.
- **Notifications** (`services::notification_service`, `components/notifications.rs`,
  `/notifications`): one socket for the whole app at
  `wss://<api>/api/notifications/socket`, opened with the subprotocols
  `["primo.notifications.v1", <access token>]` (the token is never in the URL
  or a log). It opens when a player is signed in, stays across pages, and is
  closed with all inbox state cleared when the session ends or the account
  changes. `notification_sync` frames replace the latest page and are
  reconciled by id (only ids above the highest seen raise a toast, never on
  the first load, during quiet time, for a disabled kind or on the inbox
  page). Reconnects use jittered backoff from 500 ms to 8 s; a `4003` close
  gets one token refresh (a second `4003` straight after signs out as a
  restricted account); `1008` and repeatedly refused handshakes (most likely
  the eight-connection limit, which a browser cannot tell from other
  refusals) wait a minute. The literal `sync` is sent only when the tab
  becomes visible or quiet time ends, at most six times a minute. REST:
  `GET /api/notifications?limit=20[&before=]`, `POST /api/notifications/read`
  (`{ids}` or `{through}`), `GET`/`POST /api/notifications/preferences`
  (always the complete `{inApp:{six categories}, quietUntil}`; the form is on
  the profile at `#notification-preferences`). Window events for other parts
  of the app: `primo-presence` (CustomEvent, detail `{playerId, online}`),
  `primo-notify-reconnect` (each connect: re-read `/api/friends`),
  `primo-notify-social` (a friend item arrived or left the list) and
  `primo-inbox` (the module's own UI). Items link to `/lobby?panel=friends`,
  `/game/:id` (after looking at the table again), `/tournaments/:id`,
  `/support/:id` and `/profile#account-security`.
- **Password recovery** (`/forgot-password`, `/reset-password`): the same
  confirmation whatever the address; a reset takes the 48-character emailed
  code or recovery key and a password of 8-128 characters with upper case,
  lower case, a digit and one of `!@#$%^&*(),.?":{}|<>`. Registration still
  accepts any password of six characters or more, as the server does.
- **Staff restrictions**: suspending or banning a player deletes their
  sessions on the server. Every call and the refresh then answer
  `401 Session expired`, sign-in answers `401 Invalid username or password`,
  and table sockets close with code 4003 "Account restricted". The client
  treats a refused refresh whose refresh token has not run out, and a 4003
  close (`api::socket_refused(reason)`: "Account restricted", or "Session
  expired" for a session revoked from the security settings or by a password
  reset), as "ended by the server": the session
  is cleared once (no retry loop) and the login page explains it, including
  when the following sign-in is refused. The server reports neither the kind
  of restriction nor an end time, so the client cannot show them.
- **Header**: shows the display name and bankroll (`/api/wallet`), refreshed on
  start, on page changes and when the tab regains focus. Anything that stores
  the user (`auth_service::store_user`) updates it immediately.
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
  resort, and their blind amounts are not guessed. The list endpoint has no
  format filter, so the cash/tournament filter works on the loaded rows.
- **Statistics**: `GET /api/players/me/statistics?period=&gameType=` with
  selectors on the profile. `winRate` is BB/100, `tournamentPrizes` is shown
  apart from net `winnings`.
- **Spendable chips**: the header and lobby show wallet `balance - frozen`;
  the profile lists available, reserved and total. `auth_service::forget_wallet()`
  fires the `primo-wallet` window event, on which the shell re-reads the wallet.
- **Server unreachable**: any failed request raises a banner under the header;
  the client retries every 5 seconds and clears it when the server answers.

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
- WebSocket: `wss://<host>/ws?token=<access JWT>&tableId=<table id>`, one
  socket per table, opened after taking a seat with `POST /api/tables/:id/join`

The API base URL is resolved in this order (see `src/config.rs`):

1. `primo_poker_api_url` in the browser's localStorage
2. `PRIMO_API_URL` at build time, e.g. `PRIMO_API_URL=http://127.0.0.1:8787 trunk serve`
3. `https://primo-poker-server.alabamamike.workers.dev`

What the deployed backend does, as the client relies on it:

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
