//! Who a field can send balls to, and where they arrive. **One function decides
//! routing**: [`opponents`]. Everything else here is derived from it.
//!
//! * A field's lanes along its top edge are `opponents(me)`, in that order.
//! * The dimension hole sends a copy of a sunk ball to **every** member of
//!   `opponents(sender)`: one in, N-1 out (they come out of the receivers' holes, not
//!   through a lane). A lane exit that names someone no longer an opponent goes to a
//!   random member of `opponents(sender)` instead.
//! * The lane a ball arrives through on the receiver's screen is the sender's
//!   lane there: the position of `sender` in `opponents(receiver)`.
//! * The HUD draws the opponents' thumbnails in `opponents(me)` order, so the
//!   thumbnails line up with the lanes.
//!
//! Free-for-all today: every other living player, by slot. Teams only have to
//! change [`opponents`].

use twang_core::{lane_span, Slot};

use crate::proto::ArrivalLane;

/// The living players `slot` can send to, in lane order (left to right across its
/// top edge). `alive` is the set of living players (any order). Free-for-all:
/// everyone alive except `slot`, ordered by slot.
pub fn opponents(alive: &[Slot], slot: Slot) -> Vec<Slot> {
    let mut v: Vec<Slot> = alive.iter().copied().filter(|&s| s != slot).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The order every phone shows the players in for one match: `slots` (any order)
/// shuffled by the match `seed`, so the same match gives the same order on every
/// phone and a different match a different one (humans are not always first, bots
/// not always last). Display only: it never decides who can send to whom
/// ([`opponents`] does), and lanes, thumbnails and spectator tabs all follow it.
pub fn display_order(seed: u64, slots: &[Slot]) -> Vec<Slot> {
    let mut v: Vec<Slot> = slots.to_vec();
    v.sort_unstable();
    v.dedup();
    // Fisher-Yates driven by splitmix64 (self-contained: the order must not
    // depend on a library's generator, since every phone has to agree).
    let mut state = seed ^ 0x5eed_0fd1_5b1a_7000;
    let mut next = move || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for i in (1..v.len()).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        v.swap(i, j);
    }
    v
}

/// [`opponents`] of `slot` among `alive`, in the match's [`display_order`] (left to
/// right across `slot`'s top edge, and across the HUD). `all` is everyone seated in
/// the match: the order is taken over all of them, so it does not shift when someone
/// is eliminated, it only closes up.
pub fn opponents_in_display_order(seed: u64, all: &[Slot], alive: &[Slot], slot: Slot) -> Vec<Slot> {
    let opps = opponents(alive, slot);
    let mut order = display_order(seed, all);
    order.retain(|s| opps.contains(s));
    // A slot the match does not list (never happens in a match) still gets a lane.
    let missing: Vec<Slot> = opps.iter().copied().filter(|s| !order.contains(s)).collect();
    order.extend(missing);
    order
}

/// Where a ball sent by `sender` arrives on `receiver`'s top edge, given that it
/// left at `exit_x` (field units across `field_w`). `through_lane`: the ball left
/// through `receiver`'s lane on the sender's screen, and is mirrored within that
/// lane; otherwise (a stand-in target for a lane whose owner is gone) `exit_x` is
/// spread across the whole edge and it is mirrored across the edge. Either way it enters through the sender's
/// lane on the receiver's screen, inside the lane's span.
///
/// `sender_lane` is the `(index, count)` the sender cut its exit with. The
/// sender's lanes can be a step behind the host's (an elimination the sender has
/// not heard of yet), and the sender's lane is the one the ball really left by,
/// so it is used for the in-lane position when it is given and sane
/// (`index < count`); otherwise the host's own `opponents(sender)` division.
///
/// `None` only if `sender` is not an opponent of `receiver` (or the reverse),
/// which cannot happen between two living players.
pub fn arrival_lane(
    alive: &[Slot],
    sender: Slot,
    receiver: Slot,
    exit_x: f32,
    through_lane: bool,
    sender_lane: Option<(usize, usize)>,
    field_w: f32,
) -> Option<ArrivalLane> {
    let theirs = opponents(alive, receiver);
    let index = theirs.iter().position(|&s| s == sender)?;
    let f = if through_lane {
        let (at, count) = match sender_lane.filter(|&(i, n)| i < n) {
            Some(lane) => lane,
            None => {
                let mine = opponents(alive, sender);
                (mine.iter().position(|&s| s == receiver)?, mine.len())
            }
        };
        let (lo, hi) = lane_span(at, count, field_w);
        if hi > lo {
            ((exit_x - lo) / (hi - lo)).clamp(0.0, 1.0)
        } else {
            0.5
        }
    } else {
        (exit_x / field_w).clamp(0.0, 1.0)
    };
    Some(ArrivalLane { index: index as u8, count: theirs.len() as u8, frac: 1.0 - f })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_for_all_is_everyone_else_by_slot() {
        assert_eq!(opponents(&[3, 0, 2, 1], 2), vec![0, 1, 3]);
        assert_eq!(opponents(&[0, 1], 0), vec![1]);
        assert_eq!(opponents(&[1], 1), Vec::<Slot>::new());
        // A slot that is not alive (a ghost) can still ask: it sees everyone.
        assert_eq!(opponents(&[0, 1, 2], 5), vec![0, 1, 2]);
        // Duplicates do not make a second lane.
        assert_eq!(opponents(&[1, 1, 2], 0), vec![1, 2]);
    }

    #[test]
    fn arrival_uses_the_senders_place_in_the_receivers_lanes() {
        let alive = [0u8, 1, 2, 3];
        // Slot 3 sends to slot 1: for 3 its lanes are 0,1,2 so slot 1 owns the middle.
        // It leaves at the left of that lane (x just over 1/3)...
        let a = arrival_lane(&alive, 3, 1, 1.0 / 3.0 + 0.01, true, None, 1.0).unwrap();
        // ...and arrives at slot 1's lane for 3 (index 2 of [0, 2, 3]) near its right edge.
        assert_eq!((a.index, a.count), (2, 3));
        assert!(a.frac > 0.9, "{a:?}");
        let x = a.x(1.0);
        assert!(x > 0.9 * 1.0 - 0.0 && x < 1.0 && x > 2.0 / 3.0, "{x}");
        // Duel.
        let a = arrival_lane(&[0, 1], 0, 1, 0.3, true, None, 1.0).unwrap();
        assert_eq!((a.index, a.count), (0, 1));
        assert!((a.x(1.0) - 0.7).abs() < 1e-6);
        // A stand-in target: mirrored across the edge, in the sender's lane.
        let a = arrival_lane(&alive, 0, 2, 0.25, false, None, 1.0).unwrap();
        assert_eq!((a.index, a.count), (0, 3));
        assert!((a.frac - 0.75).abs() < 1e-6);
        // Stale host geometry: slot 0 cut its exit with 4 lanes [1,2,3,4]
        // (quarters) at x 0.27, the left of lane 1's span 0.25..0.5, but the host
        // already has [2,3,4] after slot 1's elimination. The ball arrives near the
        // right of the receiver's lane (frac = 1 - 0.08), not the host's 1 - 0.81.
        let alive5 = [0u8, 2, 3, 4];
        let stale = arrival_lane(&alive5, 0, 2, 0.27, true, Some((1, 4)), 1.0).unwrap();
        assert!((stale.frac - (1.0 - 0.08)).abs() < 1e-4, "{stale:?}");
        let host_only = arrival_lane(&alive5, 0, 2, 0.27, true, None, 1.0).unwrap();
        assert!((host_only.frac - (1.0 - 0.81)).abs() < 1e-2, "{host_only:?}");
        // An out-of-range index falls back to the host's own division.
        assert_eq!(arrival_lane(&alive5, 0, 2, 0.27, true, Some((4, 4)), 1.0), Some(host_only));
        // Not an opponent: nothing.
        assert!(arrival_lane(&alive, 0, 7, 0.5, true, None, 1.0).is_none());
    }

    #[test]
    fn display_order_is_the_seeds_and_only_the_seeds() {
        let slots = [0u8, 1, 2, 3, 4, 5];
        // Same seed, same order on every phone, whatever order the roster arrives in.
        let a = display_order(77, &slots);
        assert_eq!(a, display_order(77, &[5, 3, 1, 0, 2, 4]));
        let mut sorted = a.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, slots.to_vec(), "a permutation, nobody lost or doubled");
        // Different matches differ (not one fixed order), and it is not just by-slot.
        let orders: std::collections::HashSet<Vec<Slot>> = (0..40u64).map(|s| display_order(s * 7919 + 1, &slots)).collect();
        assert!(orders.len() > 20, "{} distinct orders in 40 matches", orders.len());
        // Over many matches the humans (slots 0, 1: seated first) are not always first.
        let human_first = (0..200u64).filter(|&s| display_order(s, &slots).iter().take(2).all(|&x| x < 2)).count();
        assert!(human_first < 40, "humans first in {human_first}/200 matches (chance is 13)");
        let last_is_bot = (0..200u64).filter(|&s| display_order(s, &slots).last().is_some_and(|&x| x >= 2)).count();
        assert!(last_is_bot < 180);
    }

    #[test]
    fn lanes_in_display_order_keep_the_routing_set() {
        let all = [0u8, 1, 2, 3, 4];
        for seed in 0..30u64 {
            for me in all {
                let lanes = opponents_in_display_order(seed, &all, &all, me);
                let mut sorted = lanes.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, opponents(&all, me), "same opponents, only the order differs");
                // Someone out: the rest keep their relative order and close up.
                let alive = [0u8, 1, 3, 4];
                let less = opponents_in_display_order(seed, &all, &alive, me);
                let kept: Vec<Slot> = lanes.iter().copied().filter(|s| alive.contains(s)).collect();
                assert_eq!(less, kept);
            }
        }
        // Two players: the one lane, whatever the seed.
        assert_eq!(opponents_in_display_order(5, &[0, 1], &[0, 1], 1), vec![0]);
    }
}
