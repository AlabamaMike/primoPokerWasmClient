use serde_json::{json, Value};

use super::model::*;
use crate::services::replay_service::Replay;

fn card(text: &str) -> Value {
    let (rank, suit) = text.split_at(text.len() - 1);
    let suit = match suit {
        "s" => "spades",
        "h" => "hearts",
        "d" => "diamonds",
        _ => "clubs",
    };
    json!({ "rank": rank, "suit": suit })
}

fn cards(list: &[&str]) -> Value {
    Value::Array(list.iter().map(|text| card(text)).collect())
}

fn read(value: Value) -> Replay {
    serde_json::from_value(value).expect("a replay")
}

#[allow(clippy::too_many_arguments)]
fn frame(index: usize, phase: &str, id: &str, action: &str, chips: i64, own: bool, board: &[&str], pot: (i64, i64), stack: (i64, i64), to_call: i64) -> Value {
    json!({
        "index": index, "phase": phase, "playerId": id, "action": action, "automatic": false,
        "raised": matches!(action, "bet" | "raise"), "chips": chips, "own": own, "opponents": 1, "board": cards(board),
        "potBefore": pot.0, "potAfter": pot.1, "stackBefore": stack.0, "stackAfter": stack.1,
        "toCall": to_call, "callCost": to_call.min(stack.0), "callPrice": null
    })
}

/// Heads-up, as recorded on staging: the button calls, the big blind (the
/// player) checks, bets the flop and the button folds.
fn heads_up() -> Replay {
    let flop = ["Jh", "Ah", "5h"];
    read(json!({
        "gameId": "g1", "gameType": "texas_holdem", "format": "cash", "handNumber": 2,
        "dealerId": "b", "smallBlindId": "b", "bigBlindId": "a", "smallBlind": 5, "bigBlind": 10,
        "blindPosts": [{ "playerId": "b", "type": "small_blind", "amount": 5 }, { "playerId": "a", "type": "big_blind", "amount": 10 }],
        "seats": [{ "id": "a", "seat": 0, "username": "ann", "openingStack": 490 }, { "id": "b", "seat": 1, "username": "bob", "openingStack": 510 }],
        "truncated": false,
        "actions": [
            frame(0, "pre_flop", "b", "call", 5, false, &[], (15, 20), (505, 500), 5),
            frame(1, "pre_flop", "a", "check", 0, true, &[], (20, 20), (480, 480), 0),
            frame(2, "flop", "a", "bet", 20, true, &flop, (20, 40), (480, 460), 0),
            frame(3, "flop", "b", "fold", 0, false, &flop, (40, 40), (500, 500), 20),
        ],
        "decisions": [1, 2],
        "hero": { "playerId": "a", "cards": cards(&["6s", "Qh"]), "source": "private", "netChips": 10 },
        "settlement": {
            "communityCards": cards(&flop), "showdown": [], "pot": 40,
            "pots": [{ "amount": 40, "eligible": ["a"], "awards": [{ "playerId": "a", "amount": 40 }] }],
            "refunds": [], "winners": [{ "playerId": "a", "amount": 40 }],
            "players": [{ "id": "a", "paid": 30, "award": 40 }, { "id": "b", "paid": 10, "award": 0 }]
        }
    }))
}

/// Three players all in before the flop with 95, 305 and 500 behind
/// (staging): a main pot, a side pot and an uncalled 195 handed back.
fn multiway() -> Replay {
    let board = ["3h", "3c", "7c", "9d", "Kh"];
    let all_in = |index: usize, id: &str, chips: i64, raised: bool, pot: (i64, i64), to_call: i64| {
        json!({
            "index": index, "phase": "pre_flop", "playerId": id, "action": "all_in", "automatic": false, "raised": raised,
            "chips": chips, "own": id == "c", "opponents": 2, "board": [], "potBefore": pot.0, "potAfter": pot.1,
            "stackBefore": chips, "stackAfter": 0, "toCall": to_call, "callCost": to_call.min(chips), "callPrice": 0.4
        })
    };
    read(json!({
        "gameId": "g2", "gameType": "texas_holdem", "format": "cash", "handNumber": 2,
        "dealerId": "b", "smallBlindId": "c", "bigBlindId": "a", "smallBlind": 5, "bigBlind": 10,
        "blindPosts": [{ "playerId": "c", "type": "small_blind", "amount": 5 }, { "playerId": "a", "type": "big_blind", "amount": 10 }],
        "seats": [
            { "id": "a", "seat": 0, "username": "ann", "openingStack": 95 },
            { "id": "b", "seat": 1, "username": "bob", "openingStack": 305 },
            { "id": "c", "seat": 2, "username": "cat", "openingStack": 500 }
        ],
        "truncated": false,
        "actions": [
            all_in(0, "b", 305, true, (15, 320), 10),
            all_in(1, "c", 495, true, (320, 815), 300),
            all_in(2, "a", 85, false, (815, 900), 490),
        ],
        "decisions": [1],
        "hero": { "playerId": "c", "cards": cards(&["Ks", "Qd"]), "source": "private", "netChips": 400 },
        "settlement": {
            "communityCards": cards(&board),
            "showdown": [
                { "playerId": "a", "cards": cards(&["2c", "8s"]) },
                { "playerId": "b", "cards": cards(&["4c", "9s"]) },
                { "playerId": "c", "cards": cards(&["Ks", "Qd"]) }
            ],
            "pot": 705,
            "pots": [
                { "amount": 285, "eligible": ["a", "b", "c"], "awards": [{ "playerId": "c", "amount": 285 }] },
                { "amount": 420, "eligible": ["b", "c"], "awards": [{ "playerId": "c", "amount": 420 }] }
            ],
            "refunds": [{ "playerId": "c", "amount": 195 }],
            "winners": [{ "playerId": "c", "amount": 705 }],
            "players": [{ "id": "a", "paid": 95, "award": 0 }, { "id": "b", "paid": 305, "award": 0 }, { "id": "c", "paid": 305, "award": 705 }]
        }
    }))
}

#[test]
fn positions_stop_at_both_ends() {
    let replay = heads_up();
    let steps = Steps(&replay);
    // Deal, four actions, result.
    assert_eq!(steps.len(), 6);
    assert_eq!(steps.last(), 5);
    assert_eq!(steps.step(0), Step::Deal);
    assert_eq!(steps.step(1), Step::Action(0));
    assert_eq!(steps.step(4), Step::Action(3));
    assert_eq!(steps.step(5), Step::Result);
    assert_eq!(steps.step(99), Step::Result);
    assert_eq!(steps.back(0), 0);
    assert_eq!(steps.back(1), 0);
    assert_eq!(steps.back(99), 4);
    assert_eq!(steps.forward(4), 5);
    assert_eq!(steps.forward(5), 5);
    assert_eq!(steps.forward(usize::MAX), 5);
    assert_eq!(steps.clamp(usize::MAX), 5);
    // A hand with no recorded action still has a deal and a result.
    let mut empty = heads_up();
    empty.actions.clear();
    empty.decisions.clear();
    let steps = Steps(&empty);
    assert_eq!((steps.len(), steps.step(0), steps.step(1)), (2, Step::Deal, Step::Result));
    assert_eq!(steps.back(0), 0);
    assert_eq!(steps.forward(1), 1);
    assert_eq!(steps.pot_at(0), Some(15));
}

#[test]
fn a_decision_opens_the_table_as_it_was_faced() {
    let replay = heads_up();
    let steps = Steps(&replay);
    assert_eq!(steps.pos_before(1), 1);
    assert_eq!(steps.pos_before(2), 2);
    assert_eq!(steps.decision_at(0), None);
    assert_eq!(steps.decision_at(1), Some(1));
    assert_eq!(steps.decision_at(2), Some(2));
    assert_eq!(steps.decision_at(3), None);
    assert_eq!(steps.decision_at(5), None);
    // Facing the flop bet decision: the flop is out, nothing is bet yet
    // on this street, and the stack and pot are the frame's own.
    let table = steps.table(2);
    assert_eq!(table.phase, "flop");
    assert_eq!(table.board.len(), 3);
    assert_eq!(table.pot, Some(20));
    let me = table.seats.iter().find(|seat| seat.is_hero).unwrap();
    assert!(me.to_act);
    assert_eq!(me.stack, replay.actions[2].stack_before);
    assert_eq!(me.street_bet, None);
    assert_eq!(me.last_action, None);
}

#[test]
fn stacks_and_pot_come_from_the_frames() {
    let replay = heads_up();
    let steps = Steps(&replay);
    // The deal: opening stacks less the blinds actually posted.
    let deal = steps.table(0);
    assert_eq!(deal.pot, Some(15));
    assert_eq!(deal.board.len(), 0);
    let stack = |table: &TableView, id: &str| table.seats.iter().find(|seat| seat.id == id).unwrap().stack;
    assert_eq!(stack(&deal, "a"), Some(480));
    assert_eq!(stack(&deal, "b"), Some(505));
    let bet = |table: &TableView, id: &str| table.seats.iter().find(|seat| seat.id == id).unwrap().street_bet;
    assert_eq!((bet(&deal, "a"), bet(&deal, "b")), (Some(10), Some(5)));
    assert!(deal.seats.iter().find(|seat| seat.id == "b").unwrap().to_act);
    for (pos, frame) in replay.actions.iter().enumerate() {
        let table = steps.table(pos + 1);
        assert_eq!(table.pot, frame.pot_after);
        assert_eq!(stack(&table, &frame.player_id), frame.stack_after);
        let actor = table.seats.iter().find(|seat| seat.id == frame.player_id).unwrap();
        assert!(actor.acted);
    }
    // After the flop bet: 20 in front of the bettor, the caller's blind
    // money is in the pot and no longer in front of them.
    let after_bet = steps.table(3);
    assert_eq!((bet(&after_bet, "a"), bet(&after_bet, "b")), (Some(20), None));
    assert_eq!(after_bet.seats[0].last_action.as_deref(), Some("Bet 20"));
    let folded = steps.table(4);
    assert!(folded.seats.iter().find(|seat| seat.id == "b").unwrap().folded);
    // A frame's own value wins over arithmetic, even when they disagree.
    let mut odd = heads_up();
    odd.actions[0].stack_after = Some(1);
    odd.actions[0].pot_after = Some(2);
    let table = Steps(&odd).table(1);
    assert_eq!((stack(&table, "b"), table.pot), (Some(1), Some(2)));
}

#[test]
fn seats_are_in_dealt_order_with_markers() {
    let mut replay = multiway();
    replay.seats.reverse();
    let table = Steps(&replay).table(0);
    let order: Vec<&str> = table.seats.iter().map(|seat| seat.id.as_str()).collect();
    assert_eq!(order, ["a", "b", "c"]);
    assert!(table.seats[1].dealer && table.seats[2].small_blind && table.seats[0].big_blind);
    assert!(table.seats[2].is_hero);
    assert_eq!(table.seats.iter().filter(|seat| seat.dealer).count(), 1);
    // Heads-up: the button is also the small blind.
    let table = Steps(&heads_up()).table(0);
    let button = table.seats.iter().find(|seat| seat.id == "b").unwrap();
    assert!(button.dealer && button.small_blind && !button.big_blind);
}

#[test]
fn only_own_cards_until_the_result_then_only_the_showdown() {
    let replay = multiway();
    let steps = Steps(&replay);
    for pos in 0..steps.last() {
        for seat in steps.table(pos).seats {
            match seat.cards {
                SeatCards::Own(cards) => {
                    assert!(seat.is_hero);
                    assert_eq!(cards, replay.hero.cards);
                }
                SeatCards::Hidden(count) => assert!(!seat.is_hero && count == 2),
                other => panic!("{:?} before the result", other),
            }
        }
    }
    let result = steps.table(steps.last());
    assert!(matches!(&result.seats[0].cards, SeatCards::Shown(cards) if cards.len() == 2));
    assert!(matches!(&result.seats[2].cards, SeatCards::Own(_)));
    // No showdown: nobody's cards but the player's own, even at the result.
    let replay = heads_up();
    let steps = Steps(&replay);
    let result = steps.table(steps.last());
    assert_eq!(result.board.len(), 3);
    assert_eq!(result.seats.iter().find(|seat| seat.id == "b").unwrap().cards, SeatCards::None);
    // Unknown own cards stay face down.
    let mut unknown = heads_up();
    unknown.hero.cards.clear();
    unknown.hero.source = crate::services::replay_service::CardSource::Unavailable;
    let table = Steps(&unknown).table(1);
    assert_eq!(table.seats.iter().find(|seat| seat.is_hero).unwrap().cards, SeatCards::Hidden(2));
    // Omaha: four face-down cards.
    let mut omaha = heads_up();
    omaha.game_type = "omaha".to_string();
    assert_eq!(Steps(&omaha).table(0).seats.iter().find(|seat| !seat.is_hero).unwrap().cards, SeatCards::Hidden(4));
}

#[test]
fn refunds_and_awards_are_applied_once() {
    let replay = multiway();
    let steps = Steps(&replay);
    // Pots are itemised: the aggregate `winners` (the same 705) is not added again.
    let lines = steps.pot_lines();
    assert_eq!(lines.len(), 2);
    assert_eq!((lines[0].label.as_str(), lines[0].amount), ("Main pot", Some(285)));
    assert_eq!((lines[1].label.as_str(), lines[1].amount), ("Side pot 1", Some(420)));
    assert_eq!(steps.won("c"), Some(705));
    assert_eq!(steps.won("a"), None);
    assert_eq!(steps.refund("c"), Some(195));
    assert_eq!(steps.refund("b"), None);
    // The final stack is the opening stack plus the authoritative net; the
    // refund is inside it (last stack 0 + 195 back + 705 won = 900).
    let result = steps.table(steps.last());
    let seat = |id: &str| result.seats.iter().find(|seat| seat.id == id).unwrap();
    assert_eq!(seat("c").stack, Some(900));
    assert_eq!(seat("c").stack, Some(replay.actions[1].stack_after.unwrap() + 195 + 705));
    assert_eq!((seat("a").stack, seat("b").stack), (Some(0), Some(0)));
    assert_eq!(result.pot, Some(705));
    assert_eq!((seat("c").won, seat("c").refund, seat("c").net), (Some(705), Some(195), Some(400)));
    // Chips are conserved over the table.
    let opening: i64 = replay.seats.iter().filter_map(|seat| seat.opening_stack).sum();
    let ending: i64 = result.seats.iter().filter_map(|seat| seat.stack).sum();
    assert_eq!(opening, ending);
    let lines = steps.result_lines();
    assert_eq!(lines.iter().filter(|line| line.contains("uncalled 195 back")).count(), 1);
    assert_eq!(lines.iter().filter(|line| line.contains("collects 285")).count(), 1);
    assert_eq!(lines.iter().filter(|line| line.contains("collects 420")).count(), 1);
    assert!(!lines.iter().any(|line| line.contains("collects 705")));
    assert!(lines[0].starts_with("Board: ") && lines[0].contains("the last 5 cards were dealt with the betting over"));
    // Without itemised awards (older hands) the aggregate winners are used, once.
    let mut older = multiway();
    for pot in &mut older.settlement.pots {
        pot.awards = None;
    }
    let steps = Steps(&older);
    let lines = steps.pot_lines();
    assert_eq!(lines.len(), 1);
    assert_eq!((lines[0].label.as_str(), lines[0].amount), ("Pot", Some(705)));
    assert_eq!(steps.won("c"), Some(705));
}

#[test]
fn net_is_award_minus_paid() {
    for replay in [heads_up(), multiway()] {
        let steps = Steps(&replay);
        let mut total = 0;
        for player in &replay.settlement.players {
            let net = steps.net(&player.id).unwrap();
            assert_eq!(net, player.award.unwrap() - player.paid.unwrap());
            total += net;
        }
        assert_eq!(total, 0);
        assert_eq!(steps.net(&replay.hero.player_id), replay.hero.net_chips);
    }
    let replay = heads_up();
    let steps = Steps(&replay);
    assert_eq!((steps.net("a"), steps.net("b"), steps.net("nobody")), (Some(10), Some(-10), None));
    assert_eq!((signed(Some(10)), signed(Some(-10)), signed(Some(0)), signed(None)), ("+10".to_string(), "-10".to_string(), "0".to_string(), DASH.to_string()));
    assert!(steps.result_lines().contains(&"ann: net +10 chips (put in 30, got 40)".to_string()));
    assert_eq!(steps.result_summary(), "Result. Your net: +10 chips. Others: bob -10. Pot as recorded: 40.");
    let mut event = heads_up();
    event.format = "tournament".to_string();
    assert!(Steps(&event).result_summary().starts_with("Result. Your net: +10 chips (tournament chips, not a prize)."));
    assert!(Steps(&event).result_lines().last().unwrap().contains("not prizes"));
}

#[test]
fn a_truncated_hand_jumps_from_the_last_action_to_the_result() {
    let mut replay = heads_up();
    replay.truncated = true;
    let steps = Steps(&replay);
    assert_eq!(steps.len(), 7);
    assert_eq!(steps.step(4), Step::Action(3));
    assert_eq!(steps.forward(4), 5);
    assert_eq!(steps.step(5), Step::Gap);
    assert_eq!(steps.forward(5), 6);
    assert_eq!(steps.step(6), Step::Result);
    assert_eq!(steps.forward(6), 6);
    assert_eq!(steps.back(6), 5);
    // The gap keeps the last recorded table and nobody is "to act".
    let gap = steps.table(5);
    assert_eq!(gap.pot, replay.actions[3].pot_after);
    assert!(gap.seats.iter().all(|seat| !seat.to_act && !seat.acted));
    assert_eq!(steps.decision_at(5), None);
    assert!(steps.gap_text().contains("at most 128 actions"));
    // The result does not depend on the frames that are missing.
    assert_eq!(steps.table(6).seats.iter().find(|seat| seat.id == "a").unwrap().stack, Some(500));
    let mut event = replay.clone();
    event.format = "tournament".to_string();
    assert!(Steps(&event).gap_text().contains("at most 128 actions"));
    event.table_number = Some(2);
    assert!(Steps(&event).gap_text().contains("at most 40 actions"));
}

#[test]
fn a_short_blind_is_what_was_posted() {
    let mut replay = heads_up();
    // The big blind had 7 chips and posted all of them.
    replay.seats[0].opening_stack = Some(7);
    replay.blind_posts.as_mut().unwrap()[1].amount = Some(7);
    replay.actions.truncate(1);
    replay.actions[0].pot_before = Some(12);
    replay.decisions.clear();
    let steps = Steps(&replay);
    assert_eq!(steps.posted("a"), Some(7));
    assert_eq!(steps.stack_after_blinds("a"), Some(0));
    let deal = steps.table(0);
    let big = deal.seats.iter().find(|seat| seat.id == "a").unwrap();
    assert_eq!((big.stack, big.street_bet, big.all_in), (Some(0), Some(7), true));
    assert_eq!(deal.pot, Some(12));
    let text = steps.deal_text();
    assert!(text.contains("ann posts 7 of the 10 big blind: all the chips they had."), "{}", text);
    assert!(text.contains("bob posts the small blind of 5."), "{}", text);
}

#[test]
fn missing_values_are_dashes_never_blinds_or_zeros() {
    // An older hand: no opening stacks, no blind amounts, no frame figures.
    let mut replay = multiway();
    replay.blind_posts = None;
    for seat in &mut replay.seats {
        seat.opening_stack = None;
    }
    for frame in &mut replay.actions {
        frame.pot_before = None;
        frame.pot_after = None;
        frame.stack_before = None;
        frame.stack_after = None;
        frame.to_call = None;
        frame.call_cost = None;
        frame.call_price = None;
    }
    let steps = Steps(&replay);
    for pos in 0..=steps.last() {
        let table = steps.table(pos);
        assert!(table.seats.iter().all(|seat| seat.stack.is_none() && !seat.all_in), "position {}", pos);
        if pos < steps.last() {
            assert_eq!(table.pot, None);
        }
    }
    // The blinds' pre-flop chips are unknown; the button posted nothing.
    assert_eq!((steps.posted("a"), steps.posted("c"), steps.posted("b")), (None, None, Some(0)));
    let deal = steps.table(0);
    assert!(deal.seats.iter().all(|seat| seat.street_bet.is_none()));
    assert_eq!(steps.street_bet("b", "pre_flop", 1), Some(305));
    assert_eq!(steps.street_bet("c", "pre_flop", 2), None);
    assert!(steps.deal_text().contains("blind amounts were not recorded"));
    assert!(steps.step_text(1).contains(&format!("Pot {}", DASH)));
    // Net still comes from the settlement, which has it.
    assert_eq!(steps.net("c"), Some(400));
    // A stack known for one player is kept when another's is not.
    let mut partial = heads_up();
    partial.seats[1].opening_stack = None;
    let deal = Steps(&partial).table(0);
    assert_eq!(deal.seats.iter().find(|seat| seat.id == "a").unwrap().stack, Some(480));
    assert_eq!(deal.seats.iter().find(|seat| seat.id == "b").unwrap().stack, None);
    let result = Steps(&partial).table(5);
    assert_eq!(result.seats.iter().find(|seat| seat.id == "b").unwrap().stack, None);
    // A missing settlement entry is a dash, not a zero net.
    partial.settlement.players.retain(|player| player.id != "b");
    assert!(Steps(&partial).result_lines().contains(&format!("bob: net {}", DASH)));
    // A missing name is not invented from an id.
    partial.seats[1].username = None;
    assert_eq!(Steps(&partial).name("b"), "Player 2");
}

#[test]
fn actions_are_worded_as_at_the_table() {
    let replay = heads_up();
    let steps = Steps(&replay);
    assert_eq!(steps.action_text(0), "bob calls 5");
    assert_eq!(steps.action_text(1), "ann checks");
    assert_eq!(steps.action_text(2), "ann bets 20");
    assert_eq!(steps.action_text(3), "bob folds");
    assert_eq!(steps.step_text(3), "Flop: ann bets 20. Your decision. Pot 40");
    assert_eq!(steps.step_text(4), "Flop: bob folds. Pot 40");
    assert!(steps.deal_text().starts_with("Hand 2: 2 players are dealt in, bob has the dealer button."));
    // A raise is worded by the total in front, blind included.
    let mut raised = heads_up();
    raised.actions[0].action = "raise".to_string();
    raised.actions[0].chips = Some(25);
    assert_eq!(Steps(&raised).action_text(0), "bob raises to 30");
    assert_eq!(Steps(&raised).action_label(&raised.actions[0]), "Raise to 30");
    raised.blind_posts = None;
    assert_eq!(Steps(&raised).action_text(0), "bob raises, adding 25 chips");
    // The clock's actions are marked.
    let mut timed = heads_up();
    timed.actions[3].automatic = true;
    assert_eq!(Steps(&timed).action_text(3), "bob folds (automatic: the clock acted for them)");
    // All-in wording.
    let replay = multiway();
    let steps = Steps(&replay);
    assert_eq!(steps.action_text(0), "bob goes all in for 305");
    assert_eq!(steps.action_text(1), "cat goes all in, adding 495 chips to make it 500");
    assert_eq!(steps.action_text(2), "ann calls all in for 85");
    assert!(steps.table(3).seats.iter().all(|seat| seat.all_in));
}

#[test]
fn a_chosen_decision_is_kept_only_at_its_own_moment() {
    let replay = heads_up();
    let steps = Steps(&replay);
    // Decision 2 (the flop bet) is faced at position 2: the flop is out,
    // the pot and stack are the frame's "before" values.
    let pos = steps.pos_before(2);
    let table = steps.table(pos);
    let frame = &replay.actions[2];
    assert_eq!(table.board, frame.board);
    assert_eq!(table.pot, frame.pot_before);
    assert_eq!(table.seats.iter().find(|seat| seat.is_hero).unwrap().stack, frame.stack_before);
    assert_eq!(steps.selection_at(Some(2), pos), Some(2));
    // Stepping either way, or to the ends, lets go of it.
    assert_eq!(steps.selection_at(Some(2), steps.forward(pos)), None);
    assert_eq!(steps.selection_at(Some(2), steps.back(pos)), None);
    assert_eq!(steps.selection_at(Some(2), 0), None);
    assert_eq!(steps.selection_at(Some(2), steps.last()), None);
    assert_eq!(steps.selection_at(None, pos), None);
    // An index that is not one of the player's decisions is never kept.
    assert_eq!(steps.selection_at(Some(0), steps.pos_before(0)), None);
    assert_eq!(steps.selection_at(Some(99), steps.last()), None);
    // The first action of a hand as a decision is faced at the deal.
    let mut first = heads_up();
    first.decisions = vec![0];
    let steps = Steps(&first);
    assert_eq!((steps.pos_before(0), steps.decision_at(0)), (0, Some(0)));
    assert_eq!(steps.selection_at(Some(0), 0), Some(0));
    assert!(steps.step_text(0).ends_with("Next: your decision."));
    assert_eq!(Steps(&replay).step_text(2), "Pre-flop: ann checks. Your decision. Pot 20. Next: your decision");
}

#[test]
fn dashes_are_per_field() {
    // Seen on staging for hands from before the release: the blinds are
    // recorded, the pot and the amount to call are numbers, but no opening
    // stack is known, so every stack, call cost and call price is missing.
    let mut replay = heads_up();
    for seat in &mut replay.seats {
        seat.opening_stack = None;
    }
    for frame in &mut replay.actions {
        frame.stack_before = None;
        frame.stack_after = None;
        frame.call_cost = None;
        frame.call_price = None;
    }
    let steps = Steps(&replay);
    for pos in 0..=steps.last() {
        let table = steps.table(pos);
        assert!(table.seats.iter().all(|seat| seat.stack.is_none() && !seat.all_in), "position {}", pos);
        assert!(table.pot.is_some(), "position {}", pos);
    }
    // What is known is still shown: the pot, the blinds in front, the bets.
    let deal = steps.table(0);
    assert_eq!(deal.pot, Some(15));
    assert_eq!(deal.seats.iter().map(|seat| seat.street_bet).collect::<Vec<_>>(), [Some(10), Some(5)]);
    assert_eq!(steps.table(3).pot, Some(40));
    assert_eq!(steps.action_text(2), "ann bets 20");
    assert_eq!(steps.net("a"), Some(10));
    assert_eq!(steps.final_stack("a"), None);
    assert!(steps.deal_text().contains("posts the big blind of 10"));
    // The other way round: stacks known, one frame without a pot.
    let mut replay = heads_up();
    replay.actions[1].pot_after = None;
    let steps = Steps(&replay);
    assert_eq!(steps.table(2).pot, None);
    assert_eq!(steps.table(2).seats[0].stack, Some(480));
    assert_eq!(steps.table(3).pot, Some(40));
    // A frame without its chips: the bet in front is unknown from then on, not zero.
    replay.actions[2].chips = None;
    assert_eq!(Steps(&replay).table(3).seats[0].street_bet, None);
    assert_eq!(Steps(&replay).action_text(2), format!("ann bets {}", DASH));
}

#[test]
fn a_hand_with_no_actions_opens_on_the_result() {
    // A blind was all in: no frames, no decisions, the settlement only.
    let board = ["2c", "7d", "9h", "Jc", "Ks"];
    let replay = read(json!({
        "gameId": "g3", "gameType": "texas_holdem", "format": "cash", "handNumber": 3,
        "dealerId": "a", "smallBlindId": "a", "bigBlindId": "b", "smallBlind": 5, "bigBlind": 10,
        "blindPosts": [{ "playerId": "a", "type": "small_blind", "amount": 5 }, { "playerId": "b", "type": "big_blind", "amount": 2 }],
        "seats": [{ "id": "a", "seat": 0, "username": "ann", "openingStack": 593 }, { "id": "b", "seat": 1, "username": "bob", "openingStack": 2 }],
        "truncated": false, "actions": [], "decisions": [],
        "hero": { "playerId": "b", "cards": cards(&["Ah", "Ad"]), "source": "private", "netChips": 2 },
        "settlement": {
            "communityCards": cards(&board),
            "showdown": [{ "playerId": "a", "cards": cards(&["3s", "4s"]) }, { "playerId": "b", "cards": cards(&["Ah", "Ad"]) }],
            "pot": 4, "pots": [{ "amount": 4, "eligible": ["a", "b"], "awards": [{ "playerId": "b", "amount": 4 }] }],
            "refunds": [{ "playerId": "a", "amount": 3 }], "winners": [{ "playerId": "b", "amount": 4 }],
            "players": [{ "id": "a", "paid": 2, "award": 0 }, { "id": "b", "paid": 2, "award": 4 }]
        }
    }));
    let steps = Steps(&replay);
    assert_eq!((steps.len(), steps.last(), steps.opening_pos()), (2, 1, 1));
    assert_eq!((steps.step(0), steps.step(1)), (Step::Deal, Step::Result));
    assert_eq!((steps.back(1), steps.forward(0), steps.forward(1), steps.back(0)), (0, 1, 1, 0));
    assert_eq!((steps.next_frame(0), steps.decision_at(0), steps.selection_at(Some(0), 0)), (None, None, None));
    // The deal still shows the short blind and nobody "to act".
    let deal = steps.table(0);
    assert_eq!(deal.pot, Some(7));
    assert!(deal.seats.iter().all(|seat| !seat.to_act));
    let short = deal.seats.iter().find(|seat| seat.id == "b").unwrap();
    assert_eq!((short.stack, short.street_bet, short.all_in), (Some(0), Some(2), true));
    assert!(steps.deal_text().contains("bob posts 2 of the 10 big blind: all the chips they had."));
    let result = steps.table(1);
    assert_eq!(result.board.len(), 5);
    assert_eq!(result.seats.iter().map(|seat| seat.stack).collect::<Vec<_>>(), [Some(591), Some(4)]);
    assert_eq!(steps.result_summary(), "Result. Your net: +2 chips. Others: ann -2. Pot as recorded: 4.");
    // A hand with actions opens on the deal.
    assert_eq!(Steps(&heads_up()).opening_pos(), 0);
}

#[test]
fn an_uncalled_bet_left_in_the_pot_is_not_a_win() {
    // Staging: ann raises to 100 in total and folds to bob's all-in of 400.
    // The server lists no refund: the pot is 500 and bob is awarded 500,
    // of which 300 were his own chips that nobody called.
    let replay = read(json!({
        "gameId": "g4", "gameType": "texas_holdem", "format": "cash",
        "dealerId": "a", "smallBlindId": "a", "bigBlindId": "b", "smallBlind": 5, "bigBlind": 10,
        "blindPosts": [{ "playerId": "a", "type": "small_blind", "amount": 5 }, { "playerId": "b", "type": "big_blind", "amount": 10 }],
        "seats": [{ "id": "a", "seat": 0, "username": "ann", "openingStack": 500 }, { "id": "b", "seat": 1, "username": "bob", "openingStack": 400 }],
        "truncated": false,
        "actions": [
            frame(0, "pre_flop", "a", "raise", 95, false, &[], (15, 110), (495, 400), 5),
            frame(1, "pre_flop", "b", "all_in", 390, true, &[], (110, 500), (390, 0), 90),
            frame(2, "pre_flop", "a", "fold", 0, false, &[], (500, 500), (400, 400), 300),
        ],
        "decisions": [1],
        "hero": { "playerId": "b", "cards": cards(&["Ah", "Ad"]), "source": "private", "netChips": 100 },
        "settlement": {
            "communityCards": [], "showdown": [], "pot": 500,
            "pots": [{ "amount": 500, "eligible": ["b"], "awards": [{ "playerId": "b", "amount": 500 }] }],
            "refunds": [], "winners": [{ "playerId": "b", "amount": 500 }],
            "players": [{ "id": "a", "paid": 100, "award": 0 }, { "id": "b", "paid": 400, "award": 500 }]
        }
    }));
    let steps = Steps(&replay);
    assert_eq!((steps.net("a"), steps.net("b")), (Some(-100), Some(100)));
    assert_eq!(steps.refund("b"), None);
    assert_eq!(steps.uncalled_in_pot(), Some(("b".to_string(), 300)));
    // The headline is the net; the 500 appears only as the recorded pot.
    let summary = steps.result_summary();
    assert_eq!(summary, "Result. Your net: +100 chips. Others: ann -100. Pot as recorded: 500.");
    assert!(!summary.contains("wins") && !summary.contains("won"));
    let lines = steps.result_lines();
    assert_eq!(lines[0], "ann: net -100 chips (put in 100, got 0)");
    assert_eq!(lines[1], "bob: net +100 chips (put in 400, got 500)");
    assert_eq!(lines[2], "Pot as recorded, 500: bob collects 500");
    assert_eq!(lines[3], "The pot figure includes 300 of bob's own chips that nobody called; they came back with it.");
    assert!(!lines.iter().any(|line| line.contains("wins") || line.contains("won ")));
    let result = steps.table(steps.last());
    assert_eq!(result.seats.iter().map(|seat| (seat.stack, seat.net)).collect::<Vec<_>>(), [(Some(400), Some(-100)), (Some(500), Some(100))]);
    // When a short stack calls, the excess is a refund and is not counted again.
    assert_eq!(Steps(&multiway()).uncalled_in_pot(), None);
    assert_eq!(Steps(&heads_up()).uncalled_in_pot(), Some(("a".to_string(), 20)));
}

#[test]
fn an_uncalled_bet_listed_as_a_refund_is_handed_back_once() {
    // The guide's example for hands recorded from release 77020d9e5749:
    // blinds 1 and 2, the small blind adds 6 to reach 7, the big blind folds.
    // The frames show 9 in the pot; 5 come back as a refund, the contested
    // pot is 4, each player paid 2 and the bettor's award is 4.
    let replay = read(json!({
        "gameId": "g5", "gameType": "texas_holdem", "format": "cash",
        "dealerId": "a", "smallBlindId": "a", "bigBlindId": "b", "smallBlind": 1, "bigBlind": 2,
        "blindPosts": [{ "playerId": "a", "type": "small_blind", "amount": 1 }, { "playerId": "b", "type": "big_blind", "amount": 2 }],
        "seats": [{ "id": "a", "seat": 0, "username": "ann", "openingStack": 100 }, { "id": "b", "seat": 1, "username": "bob", "openingStack": 100 }],
        "truncated": false,
        "actions": [
            frame(0, "pre_flop", "a", "raise", 6, true, &[], (3, 9), (99, 93), 1),
            frame(1, "pre_flop", "b", "fold", 0, false, &[], (9, 9), (98, 98), 5),
        ],
        "decisions": [0],
        "hero": { "playerId": "a", "cards": cards(&["Ah", "Ad"]), "source": "private", "netChips": 2 },
        "settlement": {
            "communityCards": [], "showdown": [], "pot": 4,
            "pots": [{ "amount": 4, "eligible": ["a"], "awards": [{ "playerId": "a", "amount": 4 }] }],
            "refunds": [{ "playerId": "a", "amount": 5 }], "winners": [{ "playerId": "a", "amount": 4 }],
            "players": [{ "id": "a", "paid": 2, "award": 4 }, { "id": "b", "paid": 2, "award": 0 }]
        }
    }));
    let steps = Steps(&replay);
    assert_eq!((steps.net("a"), steps.net("b")), (Some(2), Some(-2)));
    assert_eq!(steps.refund("a"), Some(5));
    // The refund is the server's; nothing is derived from the action amounts.
    assert_eq!(steps.uncalled_in_pot(), None);
    // Before the result the gross movement is on the table: 9 in the pot.
    let before = steps.table(steps.last() - 1);
    assert_eq!(before.pot, Some(9));
    assert_eq!(before.seats.iter().map(|seat| seat.stack).collect::<Vec<_>>(), [Some(93), Some(98)]);
    let result = steps.table(steps.last());
    assert_eq!(result.seats.iter().map(|seat| (seat.stack, seat.net)).collect::<Vec<_>>(), [(Some(102), Some(2)), (Some(98), Some(-2))]);
    assert_eq!(
        steps.result_lines(),
        [
            "ann: net +2 chips (put in 2, got 4)",
            "bob: net -2 chips (put in 2, got 0)",
            "ann gets an uncalled 5 back",
            "Pot as recorded, 4: ann collects 4",
        ]
    );
    assert_eq!(steps.result_summary(), "Result. Your net: +2 chips. Others: bob -2. Pot as recorded: 4.");
    assert_eq!(steps.result_lines().iter().filter(|line| line.contains("back")).count(), 1);
}

#[test]
fn incomplete_records_keep_their_order_and_show_card_backs() {
    // The guide's missing-data table: a seat without username, seat number
    // or opening stack keeps its place under a neutral label; cards that
    // were not kept are card backs, also after the player folded.
    let replay = read(json!({
        "gameId": "g6", "gameType": "texas_holdem", "format": "cash",
        "dealerId": "b", "smallBlindId": "b", "bigBlindId": "a", "smallBlind": 5, "bigBlind": 10,
        "blindPosts": null,
        "seats": [{ "id": "b" }, { "id": "a", "username": "ann" }],
        "truncated": false,
        "actions": [{ "index": 0, "phase": "pre_flop", "playerId": "a", "action": "fold", "automatic": false, "raised": false,
            "chips": 0, "own": true, "opponents": 1, "board": [],
            "potBefore": null, "potAfter": null, "stackBefore": null, "stackAfter": null, "toCall": null, "callCost": null, "callPrice": null }],
        "decisions": [0],
        "hero": { "playerId": "a", "cards": [], "source": "unavailable", "netChips": null },
        "settlement": { "communityCards": [], "showdown": [], "pot": null, "pots": [], "refunds": [], "winners": [], "players": [] }
    }));
    let steps = Steps(&replay);
    assert_eq!(steps.seat_order().iter().map(|seat| seat.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
    assert_eq!((steps.name("b"), steps.name("a")), ("Player 1".to_string(), "ann".to_string()));
    for pos in 0..=steps.last() {
        let table = steps.table(pos);
        assert_eq!(table.seats.iter().map(|seat| seat.stack).collect::<Vec<_>>(), [None, None]);
        assert_eq!(table.pot, None);
        assert!(matches!(table.seats[1].cards, SeatCards::Hidden(2)), "own cards are backs at {}", pos);
    }
    assert!(!replay.equity_available());
    assert_eq!(steps.uncalled_in_pot(), None);
    assert!(!steps.result_lines().iter().any(|line| line.contains("back")));
}
