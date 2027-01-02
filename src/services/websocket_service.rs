// Real-time connection to one poker table.
//
// The backend serves one WebSocket per table at
//   wss://<host>/ws?token=<access JWT>&tableId=<table id>&browser=1
// (`browser=1`: a fifth connection for one player is then accepted, told
// `CONNECTION_LIMIT` in an `error` frame and closed with 4008, instead of
// being refused with an HTTP 429 that a browser cannot read) and only accepts players who have already taken a seat through
// `POST /api/tables/:id/join`.
use std::cell::Cell;
use std::rc::Rc;

use futures::channel::mpsc::{unbounded, UnboundedSender};
use futures::future::{AbortHandle, Abortable};
use futures::{SinkExt, StreamExt};
use gloo_net::websocket::{futures::WebSocket, Message, WebSocketError};
use gloo_timers::callback::Interval;
use serde_json::{json, Value};
use yew::Callback;

use crate::config;
use crate::services::api;
use crate::services::protocol::{frame, TableEvent};
use crate::types::PokerError;

pub const HEARTBEAT_INTERVAL_MS: u32 = 10_000;
/// Literal text frame for an inactive tab; answered with the literal `pong`.
pub const KEEP_ALIVE_PING: &str = "ping";

/// The page is in a background tab or the screen is off.
pub fn tab_hidden() -> bool {
    web_sys::window()
        .and_then(|window| window.document())
        .map_or(false, |document| document.hidden())
}

/// Handle to an open table socket. Dropping it closes the connection.
pub struct TableSocket {
    outgoing: UnboundedSender<String>,
    reader: AbortHandle,
    muted: Rc<Cell<bool>>,
    _heartbeat: Interval,
}

impl TableSocket {
    pub fn connect(
        table_id: &str,
        player_id: &str,
        board: Option<u32>,
        on_event: Callback<TableEvent>,
    ) -> Result<Self, PokerError> {
        let token = api::access_token()
            .ok_or_else(|| PokerError::AuthenticationError("Please sign in again".to_string()))?;
        // `&table=N`: the tournament table a spectator wants to follow from
        // the start. A number the event does not have is answered (with
        // `browser=1`) by an `error` frame with `INVALID_TABLE_NUMBER` and
        // close 4000.
        let url = format!(
            "{}/ws?token={}&tableId={}&browser=1{}",
            config::ws_base(),
            token,
            table_id,
            board.filter(|number| *number > 1).map(|number| format!("&table={}", number)).unwrap_or_default()
        );
        let socket = WebSocket::open(&url)
            .map_err(|e| PokerError::WebSocketError(format!("Could not open connection: {}", e)))?;
        let (mut sink, mut stream) = socket.split();

        // Writer: forwards queued frames until the handle is dropped.
        // Nothing is written once the reader has seen the close: a frame
        // queued in that instant (a heartbeat, a click) would only log a
        // browser error about a closing socket.
        let closed = Rc::new(Cell::new(false));
        let (outgoing, mut queue) = unbounded::<String>();
        let writer_closed = closed.clone();
        let muted = Rc::new(Cell::new(false));
        let writer_muted = muted.clone();
        wasm_bindgen_futures::spawn_local(async move {
            while let Some(text) = queue.next().await {
                if writer_muted.get() {
                    // Leaving: the socket stays open, nothing more is said.
                    continue;
                }
                if writer_closed.get() || sink.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        // Reader: turns frames into events until the socket closes.
        let (expected_table, expected_player) = (table_id.to_string(), player_id.to_string());
        let (reader, registration) = AbortHandle::new_pair();
        let read_loop = async move {
            while let Some(message) = stream.next().await {
                if message.is_err() {
                    closed.set(true);
                }
                match message {
                    Ok(Message::Text(text)) => {
                        // A full private state is checked BEFORE any part
                        // of its frame is passed on: one that names another
                        // player or table is dropped whole; otherwise what
                        // it proves goes first.
                        match crate::services::protocol::check_sync(&text, &expected_table, &expected_player) {
                            crate::services::protocol::SyncCheck::Foreign => {
                                on_event.emit(TableEvent::SyncRejected);
                                continue;
                            }
                            crate::services::protocol::SyncCheck::Proof(proof) => on_event.emit(TableEvent::SyncProof(proof)),
                            crate::services::protocol::SyncCheck::NotASync => {}
                        }
                        let (version, deal, event) = TableEvent::parse_frame_with_deal(&text);
                        if let Some(version) = version {
                            on_event.emit(TableEvent::Version(version));
                        }
                        if let Some(deal) = deal {
                            on_event.emit(deal);
                        }
                        if let Some(event) = event {
                            if let TableEvent::HandResult(result) = &event {
                                note_hand_complete(result.game_id.as_deref());
                            }
                            // These frames announce that the table is
                            // closing this socket: the browser already
                            // has it as CLOSING, and anything written now
                            // (a heartbeat, a state request) would only
                            // log a browser error.
                            if matches!(
                                event,
                                TableEvent::Refused(_)
                                    | TableEvent::AccountRestricted { .. }
                                    | TableEvent::ClubAccessRevoked
                                    | TableEvent::CommunityAccessRevoked
                                    | TableEvent::ConnectionLimit { .. }
                            ) {
                                closed.set(true);
                            }
                            on_event.emit(event);
                        }
                    }
                    Ok(Message::Bytes(_)) => {}
                    Err(WebSocketError::ConnectionClose(close)) => {
                        on_event.emit(TableEvent::Closed(close.code, close.reason));
                        return;
                    }
                    Err(error) => {
                        on_event.emit(TableEvent::Closed(1006, error.to_string()));
                        return;
                    }
                }
            }
            closed.set(true);
            on_event.emit(TableEvent::Closed(1000, String::new()));
        };
        wasm_bindgen_futures::spawn_local(async move {
            let _ = Abortable::new(read_loop, registration).await;
        });

        let heartbeat = {
            let outgoing = outgoing.clone();
            let player_id = player_id.to_string();
            Interval::new(HEARTBEAT_INTERVAL_MS, move || {
                // A hidden tab sends the literal `ping`: the server answers
                // `pong` without waking the table, and it does not count
                // towards the socket's message limit. A visible tab keeps
                // the JSON heartbeat, which also proves the table itself
                // is answering.
                let text = if tab_hidden() {
                    KEEP_ALIVE_PING.to_string()
                } else {
                    frame("heartbeat", json!({ "playerId": player_id }))
                };
                let _ = outgoing.unbounded_send(text);
            })
        };

        Ok(Self {
            outgoing,
            reader,
            muted,
            _heartbeat: heartbeat,
        })
    }

    /// Write nothing more on this socket, and keep it open. For the
    /// moments between asking to leave and the server closing the socket:
    /// the browser already has it as closing then, and a heartbeat or a
    /// state request written in that instant only logs a browser error.
    pub fn mute(&self) {
        self.muted.set(true);
    }

    pub fn send(&self, kind: &str, payload: Value) {
        let _ = self.outgoing.unbounded_send(frame(kind, payload));
    }
}

thread_local! {
    /// The hand last announced with `HAND_COMPLETE_EVENT`.
    static LAST_COMPLETE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// A hand finished at a table this page follows: tell the rest of the
/// app once (the activity board refreshes on it). The same hand seen
/// again, on another socket or after a reconnect, is not announced twice.
fn note_hand_complete(game_id: Option<&str>) {
    let fresh = LAST_COMPLETE.with(|last| {
        let mut last = last.borrow_mut();
        match game_id {
            Some(id) if last.as_deref() == Some(id) => false,
            Some(id) => {
                *last = Some(id.to_string());
                true
            }
            // An older server names no hand: every result counts.
            None => true,
        }
    });
    if fresh {
        api::notify(crate::services::protocol::HAND_COMPLETE_EVENT);
    }
}

/// Restore our "active" status after a reconnect.
///
/// When a player's socket closes the backend marks the player "disconnected"
/// and from then on rejects their actions ("Player not active in game").
/// Opening a new socket does not undo that: the status is only restored when
/// a frame naming the player arrives while their registered connection is
/// flagged as closed. Opening a second, short-lived socket and closing it
/// again puts the registration in exactly that state without touching the
/// main socket, so the next `request_state_sync` sent on the main socket restores the
/// status. `on_done` fires once the short-lived socket has been closed.
pub fn bounce_presence(table_id: &str, on_done: Callback<()>) {
    let Some(token) = api::access_token() else {
        on_done.emit(());
        return;
    };
    let url = format!(
        "{}/ws?token={}&tableId={}&browser=1",
        config::ws_base(),
        token,
        table_id
    );
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(socket) = WebSocket::open(&url) {
            let (mut sink, mut stream) = socket.split();
            // The first frame (`connection_established`) proves the table
            // has registered this socket; then close it again.
            let _ = stream.next().await;
            let _ = sink.close().await;
        }
        on_done.emit(());
    });
}

impl Drop for TableSocket {
    fn drop(&mut self) {
        self.reader.abort();
        self.outgoing.close_channel();
    }
}
