//! Deal receipts (Phase 8B). The table publishes a commitment to each
//! hand's deal (`dealCommitment`, 64 lowercase hex) when the hand starts.
//! The first value seen for a `gameId` is the player's receipt: it is kept
//! as it is across reconnects, later values (table states, `hand_complete`)
//! are compared with it, and the replay page checks the finished hand
//! against it.
//!
//! A commitment is not a secret, but it belongs to what one account saw:
//! the book is kept per account, holds the last `MAX_HANDS` hands, and is
//! emptied when another account signs in. It holds no cards.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

/// Hands kept; the oldest go first.
pub(crate) const MAX_HANDS: usize = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub game_id: String,
    /// The first commitment seen for this hand.
    pub commitment: String,
    /// When it was saved (Unix ms, this device's clock).
    pub saved_at: f64,
    /// A later frame of the same hand carried a different value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub differing: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Book {
    /// The account these receipts belong to.
    pub player: String,
    pub hands: Vec<Receipt>,
}

/// What noting a commitment did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Noted {
    /// The first for this hand: saved.
    Saved,
    /// The same as the receipt.
    Same,
    /// Different from the receipt, for the first time: the receipt stays.
    Differs,
    /// Different again (already recorded); nothing new.
    StillDiffers,
    /// Not a commitment, or no hand named: ignored.
    Ignored,
}

/// A commitment is exactly 64 lowercase hexadecimal characters.
pub(crate) fn is_commitment(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Book {
    /// The book for `player`: emptied if it was another account's.
    pub fn claimed_by(mut self, player: &str) -> Book {
        if self.player != player {
            self.player = player.to_string();
            self.hands.clear();
        }
        self
    }

    pub fn get(&self, game_id: &str) -> Option<&Receipt> {
        self.hands.iter().find(|receipt| receipt.game_id == game_id)
    }

    /// Take in a commitment seen for `game_id`. The first is the receipt
    /// and is never replaced.
    pub fn note(&mut self, game_id: &str, commitment: &str, now: f64) -> Noted {
        if game_id.is_empty() || !is_commitment(commitment) {
            return Noted::Ignored;
        }
        if let Some(receipt) = self.hands.iter_mut().find(|receipt| receipt.game_id == game_id) {
            if receipt.commitment == commitment {
                return Noted::Same;
            }
            if receipt.differing.is_some() {
                return Noted::StillDiffers;
            }
            receipt.differing = Some(commitment.to_string());
            return Noted::Differs;
        }
        self.hands.push(Receipt { game_id: game_id.to_string(), commitment: commitment.to_string(), saved_at: now, differing: None });
        if self.hands.len() > MAX_HANDS {
            let overflow = self.hands.len() - MAX_HANDS;
            self.hands.drain(..overflow);
        }
        Noted::Saved
    }
}

// ---------------------------------------------------------------------------
// The book of the signed-in account, in the browser.
// ---------------------------------------------------------------------------

const KEY: &str = "primo_deal_receipts_v1";

thread_local! {
    static BOOK: RefCell<Option<Book>> = const { RefCell::new(None) };
}

fn player_id() -> String {
    crate::services::auth_service::stored_user().map(|user| user.id.to_string()).unwrap_or_default()
}

/// Run `work` on the signed-in account's book; store it when `work` says
/// it changed. Without an account nothing is read or kept.
fn with_book<R>(work: impl FnOnce(&mut Book) -> (R, bool)) -> Option<R> {
    let player = player_id();
    if player.is_empty() {
        BOOK.with(|kept| *kept.borrow_mut() = None);
        return None;
    }
    BOOK.with(|kept| {
        let mut kept = kept.borrow_mut();
        let stale = kept.as_ref().is_none_or(|book| book.player != player);
        if stale {
            let stored: Book = crate::services::api::session_get(KEY).unwrap_or_default();
            let foreign = stored.player != player && !stored.hands.is_empty();
            let book = stored.claimed_by(&player);
            if foreign {
                // Another account's receipts are not kept beside ours.
                crate::services::api::session_set(KEY, &book);
            }
            *kept = Some(book);
        }
        let book = kept.as_mut().expect("the book was just set");
        let (result, changed) = work(book);
        if changed {
            crate::services::api::session_set(KEY, book);
        }
        Some(result)
    })
}

/// The signed-in account may have changed: if the stored book is another
/// account's, it is emptied now rather than at this account's first hand.
/// (For the app shell's session listener; the table and the replay page
/// do the same whenever they touch the book.)
#[allow(dead_code)]
pub(crate) fn account_changed() {
    BOOK.with(|kept| *kept.borrow_mut() = None);
    let _ = with_book(|_| ((), false));
}

/// A table frame named a hand and its commitment.
pub(crate) fn note(game_id: &str, commitment: &str) -> Noted {
    let now = js_sys::Date::now();
    with_book(|book| {
        let noted = book.note(game_id, commitment, now);
        (noted, matches!(noted, Noted::Saved | Noted::Differs))
    })
    .unwrap_or(Noted::Ignored)
}

/// The receipt this account saved for `game_id` on this device, if any.
/// Read from storage each time: the hand may have been played in another tab.
pub(crate) fn saved(game_id: &str) -> Option<Receipt> {
    BOOK.with(|kept| *kept.borrow_mut() = None);
    with_book(|book| (book.get(game_id).cloned(), false)).flatten()
}

/// This account saw the hand at the table in this browser within the
/// last `window_ms` (its receipt is that recent).
pub(crate) fn seen_within(game_id: &str, window_ms: f64) -> bool {
    saved(game_id).is_some_and(|receipt| js_sys::Date::now() - receipt.saved_at <= window_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::protocol::deal_in;
    use serde_json::json;

    const A: &str = "6ad15f441d659d2c4e39b7d95887d5a887d83a9be1cc9b1bcb86853768d3b0b3";
    const B: &str = "4dc57e84711e41ec8420922e3b5b4101247fe329c8d87e4e9d7f7efc1e05ea3e";

    #[test]
    fn a_commitment_is_64_lowercase_hex() {
        assert!(is_commitment(A));
        assert!(!is_commitment(&A.to_uppercase()));
        assert!(!is_commitment(&A[1..]));
        assert!(!is_commitment(&format!("{}0", A)));
        assert!(!is_commitment(&format!("{}g", &A[1..])));
        assert!(!is_commitment(""));
    }

    #[test]
    fn the_first_commitment_is_the_receipt_and_is_never_replaced() {
        let mut book = Book::default().claimed_by("me");
        assert_eq!(book.note("g1", A, 1.0), Noted::Saved);
        // A reconnect, later table states and the result repeat it.
        assert_eq!(book.note("g1", A, 2.0), Noted::Same);
        // A different value later: said once, the original kept.
        assert_eq!(book.note("g1", B, 3.0), Noted::Differs);
        assert_eq!(book.note("g1", B, 4.0), Noted::StillDiffers);
        assert_eq!(book.note("g1", A, 5.0), Noted::Same);
        let receipt = book.get("g1").unwrap();
        assert_eq!((receipt.commitment.as_str(), receipt.saved_at, receipt.differing.as_deref()), (A, 1.0, Some(B)));
        // Another table of a tournament has its own game id.
        assert_eq!(book.note("g2", B, 6.0), Noted::Saved);
        assert_eq!(book.get("g2").unwrap().commitment, B);
        // Not a commitment, or no hand.
        assert_eq!(book.note("g3", "abc", 7.0), Noted::Ignored);
        assert_eq!(book.note("", A, 7.0), Noted::Ignored);
        assert!(book.get("g3").is_none());
    }

    #[test]
    fn the_book_is_bounded_and_never_shared_between_accounts() {
        let mut book = Book::default().claimed_by("me");
        for hand in 0..MAX_HANDS + 25 {
            book.note(&format!("g{}", hand), A, hand as f64);
        }
        assert_eq!(book.hands.len(), MAX_HANDS);
        assert!(book.get("g24").is_none() && book.get("g25").is_some() && book.get(&format!("g{}", MAX_HANDS + 24)).is_some());
        // The same account keeps it; another account starts empty.
        let same = book.clone().claimed_by("me");
        assert_eq!(same.hands.len(), MAX_HANDS);
        let other = book.claimed_by("someone else");
        assert_eq!((other.player.as_str(), other.hands.len()), ("someone else", 0));
        // What is stored holds ids, hashes and times only.
        let stored = serde_json::to_value(&same.hands[0]).unwrap();
        let keys: Vec<&str> = stored.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["commitment", "game_id", "saved_at"]);
    }

    #[test]
    fn the_commitment_is_found_wherever_a_frame_carries_it() {
        // As recorded on staging (a7df43d41f70).
        let started = json!({"type":"game_started","payload":{"gameId":"g1","tableId":"t","handNumber":1,"dealCommitment":A,"stateVersion":7}});
        let state = json!({"type":"table_state_update","payload":{"tableId":"t","gameState":{"gameId":"g1","phase":"pre_flop","dealCommitment":A}}});
        let complete = json!({"type":"hand_complete","payload":{"dealCommitment":A,"gameId":"g1","winners":[]}});
        let sync = json!({"type":"state_sync_response","payload":{"tableState":{"gameState":{"gameId":"g1","dealCommitment":A}}}});
        for frame in [started, state, complete, sync] {
            assert_eq!(deal_in(&frame), Some(("g1".to_string(), A.to_string())), "{}", frame["type"]);
        }
        // Between hands, an older server, a frame without a hand.
        assert_eq!(deal_in(&json!({"type":"table_state_update","payload":{"gameState":null}})), None);
        assert_eq!(deal_in(&json!({"type":"hand_complete","payload":{"gameId":"g1"}})), None);
        assert_eq!(deal_in(&json!({"type":"hand_complete","payload":{"dealCommitment":A}})), None);
        assert_eq!(deal_in(&json!({"type":"heartbeat_ack"})), None);
    }
}
