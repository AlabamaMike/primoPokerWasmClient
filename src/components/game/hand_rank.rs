// Names the best poker hand that can be made from a set of known cards.
//
// This is information for the local player about their own cards only. The
// backend does not evaluate hands at showdown, so nothing here is presented
// as a result.
use crate::services::protocol::CardDto;

fn rank_name(rank: u8) -> &'static str {
    match rank {
        14 => "Ace",
        13 => "King",
        12 => "Queen",
        11 => "Jack",
        10 => "Ten",
        9 => "Nine",
        8 => "Eight",
        7 => "Seven",
        6 => "Six",
        5 => "Five",
        4 => "Four",
        3 => "Three",
        2 => "Two",
        _ => "?",
    }
}

fn plural(rank: u8) -> String {
    match rank {
        6 => "Sixes".to_string(),
        other => format!("{}s", rank_name(other)),
    }
}

/// Highest card of the best straight in `ranks` (distinct or not), if any.
fn straight_high(ranks: &[u8]) -> Option<u8> {
    let mut present = [false; 15];
    for &rank in ranks {
        if (2..=14).contains(&rank) {
            present[rank as usize] = true;
        }
    }
    // The ace also plays low, below the two.
    present[1] = present[14];
    (5..=14u8)
        .rev()
        .find(|&high| (0..5).all(|offset| present[(high - offset) as usize]))
}

/// Describe the best hand in `cards` (two to seven cards), e.g.
/// "Two pair, Kings and Sevens". `None` when a card is not recognised.
pub fn describe(cards: &[CardDto]) -> Option<String> {
    if cards.len() < 2 || cards.iter().any(|card| card.rank_value() == 0) {
        return None;
    }
    let mut ranks: Vec<u8> = cards.iter().map(CardDto::rank_value).collect();
    ranks.sort_unstable_by(|a, b| b.cmp(a));

    // Flush and straight flush.
    let mut flush_ranks: Option<Vec<u8>> = None;
    for suit in ["hearts", "diamonds", "clubs", "spades"] {
        let mut suited: Vec<u8> = cards
            .iter()
            .filter(|card| card.suit == suit)
            .map(CardDto::rank_value)
            .collect();
        if suited.len() >= 5 {
            suited.sort_unstable_by(|a, b| b.cmp(a));
            flush_ranks = Some(suited);
        }
    }
    if let Some(suited) = &flush_ranks {
        if let Some(high) = straight_high(suited) {
            return Some(if high == 14 {
                "Royal flush".to_string()
            } else {
                format!("Straight flush, {} high", rank_name(high))
            });
        }
    }

    // Groups of equal rank, biggest group first, then highest rank.
    let mut groups: Vec<(usize, u8)> = Vec::new();
    for &rank in &ranks {
        match groups.iter_mut().find(|(_, r)| *r == rank) {
            Some(group) => group.0 += 1,
            None => groups.push((1, rank)),
        }
    }
    groups.sort_unstable_by(|a, b| b.cmp(a));
    let (top_count, top_rank) = groups[0];
    let second = groups.get(1).copied();

    if top_count == 4 {
        return Some(format!("Four of a kind, {}", plural(top_rank)));
    }
    if top_count == 3 {
        if let Some((count, rank)) = second {
            if count >= 2 {
                return Some(format!(
                    "Full house, {} full of {}",
                    plural(top_rank),
                    plural(rank)
                ));
            }
        }
    }
    if let Some(suited) = &flush_ranks {
        return Some(format!("Flush, {} high", rank_name(suited[0])));
    }
    if let Some(high) = straight_high(&ranks) {
        return Some(format!("Straight, {} high", rank_name(high)));
    }
    if top_count == 3 {
        return Some(format!("Three of a kind, {}", plural(top_rank)));
    }
    if top_count == 2 {
        if let Some((2, rank)) = second {
            return Some(format!("Two pair, {} and {}", plural(top_rank), plural(rank)));
        }
        return Some(format!("Pair of {}", plural(top_rank)));
    }
    Some(format!("{} high", rank_name(ranks[0])))
}
