mod common;
use rand::{Rng, SeedableRng};
use twang_core::*;

/// Drive a solo Duel field for `secs`, dropping a ball every `interval` seconds from
/// the top at a random angle at base speed. Returns (dropped, conceded, caught, fired).
fn solo(tuning: BotTuning, seed: u64, secs: f32, interval: f32, speeds: Option<(f32, f32)>) -> (u32, u32, u32, u32) {
    let t = Tunables::default();
    let layout = layout_for(Mode::Duel, 0, &[1], seed);
    let mut sim = FieldSim::new(layout, t.clone(), 0);
    let mut bot = BotController::with_tuning(tuning, seed);
    let mut rng = rand_pcg::Pcg64Mcg::seed_from_u64(seed ^ 0xABCD);
    let (mut dropped, mut conceded, mut caught, mut fired) = (0, 0, 0, 0);
    let dt = 1.0 / 60.0;
    let mut next_drop = 0.5;
    let mut now = 0.0f32;
    let mut id = 0;
    while now < secs {
        if now >= next_drop {
            let x = rng.gen_range(0.2..0.8);
            let ang = rng.gen_range(-0.6f32..0.6);
            let speed = speeds.map_or(t.base_ball_speed, |(lo, hi)| rng.gen_range(lo..hi));
            sim.spawn_ball(BallEntry::drop_in(id, x, ang, speed));
            id += 1;
            dropped += 1;
            next_drop += interval;
        }
        let touches = bot.update(&sim, dt);
        for p in touches {
            assert!(p.x >= 0.0 && p.x <= 1.0 && p.y >= 0.0 && p.y <= t.touch_zone_height() + 1e-4, "{touches:?}");
        }
        sim.set_touches(&touches);
        for e in sim.step(dt) {
            match e {
                FieldEvent::GoalConceded { .. } => conceded += 1,
                FieldEvent::Caught { .. } => caught += 1,
                FieldEvent::Fired { .. } => fired += 1,
                _ => {}
            }
        }
        now += dt;
    }
    (dropped, conceded, caught, fired)
}

/// Concede rate over `seeds` solo runs of 120 s each; also returns total catches and fires.
fn rate(label: &str, tuning: BotTuning, seeds: std::ops::RangeInclusive<u64>) -> (f32, u32, u32) {
    rate_at(label, tuning, seeds, None)
}

/// As [`rate`], with every ball dropped at a speed drawn from `speeds` (default: base speed).
fn rate_at(label: &str, tuning: BotTuning, seeds: std::ops::RangeInclusive<u64>, speeds: Option<(f32, f32)>) -> (f32, u32, u32) {
    let (mut d, mut c, mut ca, mut fi) = (0, 0, 0, 0);
    for seed in seeds {
        let (dropped, conceded, caught, fired) = solo(tuning, seed, 120.0, 3.0, speeds);
        d += dropped;
        c += conceded;
        ca += caught;
        fi += fired;
    }
    let r = c as f32 / d as f32;
    println!("{label}: conceded {c}/{d} = {:.1}%  caught {ca} fired {fi}", r * 100.0);
    (r, ca, fi)
}

#[test]
fn normal_bot_defends_catches_and_fires() {
    let (r, caught, fired) = rate("Normal", Difficulty::Normal.tuning(), 1..=12);
    assert!((0.15..=0.25).contains(&r), "normal concede rate {r}");
    assert!(caught >= 1 && fired >= 1, "caught {caught} fired {fired}");
}

#[test]
fn easy_bot_concede_rate_and_never_catches() {
    let (r, caught, _) = rate("Easy", Difficulty::Easy.tuning(), 1..=12);
    assert!((0.35..=0.50).contains(&r), "easy concede rate {r}");
    assert_eq!(caught, 0, "easy never narrows the band");
}

#[test]
fn hard_bot_concede_rate_and_catches() {
    let (r, caught, fired) = rate("Hard", Difficulty::Hard.tuning(), 1..=12);
    assert!((0.05..=0.12).contains(&r), "hard concede rate {r}");
    assert!(caught >= 1 && fired >= 1);
}

/// The skill curve end to end: concede rate against skill `s`.
///
/// Same harness as above, `SEEDS` seeds of 120 s per grid point (the drop sequence
/// depends only on the seed, so every point faces identical balls). Noise: with ~960
/// drops a point the binomial sigma is about 1.3 pp, so the rate may rise by at most
/// `NOISE` (2 pp) from one grid point to the next; the curve as a whole must fall
/// clearly (Easy to Ace by at least 25 pp, Ace strictly below Hard).
#[test]
fn concede_rate_falls_with_skill_and_hits_the_spec_bands() {
    const SEEDS: u64 = 24;
    const NOISE: f32 = 0.02;
    let grid = [0.0f32, 0.25, 0.5, 0.75, 1.0, 1.1, 1.25];
    println!("skill  conceded/dropped  rate    caught fired");
    let rates: Vec<f32> = grid
        .iter()
        .map(|&s| rate(&format!("s={s:<4}"), BotTuning::at_skill(s), 1..=SEEDS).0)
        .collect();
    for w in rates.windows(2) {
        assert!(w[1] <= w[0] + NOISE, "concede rate rose from {} to {}: {rates:?}", w[0], w[1]);
    }
    assert!(rates[6] < rates[4], "Ace must concede less than Hard: {rates:?}");
    assert!(rates[0] - rates[6] >= 0.25, "curve too flat: {rates:?}");
    // Above Hard the bot stays beatable: Climb level 30 runs at 1.1, Endless tops out at Ace.
    // (v0.6.0: the Duel planets are gone and wells and the hole come and go instead, which moved
    // this point from 6-8% to about 8.5%: the band is 6-9%.)
    assert!((0.06..=0.09).contains(&rates[5]), "s=1.1 rate {}", rates[5]);
    assert!((0.03..=0.05).contains(&rates[6]), "s=1.25 rate {}", rates[6]);
    assert!((0.35..=0.50).contains(&rates[0]), "s=0 rate {}", rates[0]);
    assert!((0.15..=0.25).contains(&rates[2]), "s=0.5 rate {}", rates[2]);
    assert!((0.05..=0.12).contains(&rates[4]), "s=1.0 rate {}", rates[4]);
}

/// Climb level 30 must be winnable: a scripted shooter that only fires power shots
/// (speed at or above the power threshold, up to the speed cap) still gets past a
/// 1.1 bot at least one time in ten.
#[test]
fn bot_at_1_1_still_concedes_power_shots() {
    let t = Tunables::default();
    let (r, ..) = rate_at("s=1.1 vs power shots", BotTuning::at_skill(1.1), 1..=24, Some((t.power_threshold, t.max_ball_speed)));
    assert!(r >= 0.10, "a 1.1 bot concedes only {r} of power shots");
    // And the very top is no wall either.
    let (ace, ..) = rate_at("Ace vs power shots", BotTuning::at_skill(MAX_SKILL), 1..=24, Some((t.power_threshold, t.max_ball_speed)));
    assert!(ace >= 0.10, "Ace concedes only {ace} of power shots");
}

#[test]
fn bot_is_deterministic_per_seed() {
    let t = Difficulty::Normal.tuning();
    assert_eq!(solo(t, 3, 30.0, 3.0, None), solo(t, 3, 30.0, 3.0, None));
}

/// The bot fires the ball it holds towards the lane it chose, and the ball leaves
/// through that lane (not by any exit, the dimension hole, or a passive bounce off the band
/// that reached the top edge). Each `Fired` ball is paired with the bot's aim at the
/// moment it was fired; when the aim was in an opponent's lane the ball's exit must
/// be `Exit::Lane` to that opponent, in nearly every case, and all lanes get chosen.
#[test]
fn bot_plays_party_field_and_aims_at_a_lane() {
    let t = Tunables::default();
    let layout = layout_for(Mode::Party, 0, &[1, 2, 3], 21);
    let mut sim = FieldSim::new(layout.clone(), t.clone(), 0);
    let mut bot = BotController::new(Difficulty::Hard, 5);
    let mut rng = rand_pcg::Pcg64Mcg::seed_from_u64(77);
    // Ball id -> (the slot whose lane the bot aimed at, or None for the hole), set when it fires.
    let mut aimed: std::collections::HashMap<u32, Option<u8>> = std::collections::HashMap::new();
    let (mut through_aim, mut elsewhere) = (0usize, 0usize);
    let mut lanes_hit = std::collections::BTreeSet::new();
    let mut lanes_chosen = std::collections::BTreeSet::new();
    let mut now = 0.0f32;
    let mut next_drop = 0.0;
    let mut id = 0;
    while now < 240.0 {
        if now >= next_drop {
            sim.spawn_ball(BallEntry::drop_in(id, rng.gen_range(0.2..0.8), rng.gen_range(-0.5f32..0.5), 0.9));
            id += 1;
            next_drop += 4.0;
        }
        let touches = bot.update(&sim, 1.0 / 60.0);
        // `update` ran just before the step, so the aim in force now is the one the
        // ball is fired with.
        let aim = bot.aim_point();
        sim.set_touches(&touches);
        for e in sim.step(1.0 / 60.0) {
            match e {
                FieldEvent::Fired { id, .. } => {
                    let aim = aim.expect("a ball is only fired while the bot is holding it, with an aim");
                    let slot = (aim.y >= t.field_h).then(|| layout.lane_at(aim.x, t.field_w).expect("lane").1);
                    if let Some(s) = slot {
                        lanes_chosen.insert(s);
                    }
                    aimed.insert(id, slot);
                }
                FieldEvent::BallExited { id, via, .. } => {
                    // Only balls the bot fired at a lane count (passive bounces and hole aims do not).
                    if let Some(Some(want)) = aimed.remove(&id) {
                        match via {
                            Exit::Lane { slot, .. } if slot == want => {
                                through_aim += 1;
                                lanes_hit.insert(slot);
                            }
                            _ => elsewhere += 1,
                        }
                    }
                }
                _ => {}
            }
        }
        now += 1.0 / 60.0;
    }
    println!("fired at a lane and left through it: {through_aim}; left elsewhere: {elsewhere}; chosen {lanes_chosen:?}");
    assert!(through_aim >= 10, "only {through_aim} fired balls left through the lane the bot chose ({elsewhere} elsewhere)");
    assert!(through_aim >= 4 * elsewhere, "{through_aim} through the chosen lane, {elsewhere} elsewhere");
    assert_eq!(lanes_chosen.len(), 3, "the bot chose only {lanes_chosen:?}");
    assert_eq!(lanes_hit.len(), 3, "balls only ever left through {lanes_hit:?}");
}

/// A slow ball must not die on the bot's band: a taut bounce is scaled by
/// `power_ref_width / width`, so a bot bouncing with its wide default band handed a
/// 0.6/s ball back at about 0.4/s, and the Practice Duel stalled for ~30 s with the
/// ball on the bot's side. The median bounce off an Easy bot (never catches) stays
/// above half the base speed.
#[test]
fn easy_bot_does_not_deaden_a_slow_ball() {
    let t = Tunables::default();
    let mut speeds = Vec::new();
    for seed in 1..=12u64 {
        let layout = layout_for(Mode::Duel, 0, &[1], seed);
        let mut sim = FieldSim::new(layout, t.clone(), 0);
        let mut bot = BotController::with_tuning(Difficulty::Easy.tuning(), seed);
        let mut rng = rand_pcg::Pcg64Mcg::seed_from_u64(seed ^ 0xABCD);
        let dt = 1.0 / 60.0;
        let (mut now, mut next_drop, mut id) = (0.0f32, 0.5f32, 0);
        while now < 120.0 {
            if now >= next_drop {
                sim.spawn_ball(BallEntry::drop_in(id, rng.gen_range(0.2..0.8), rng.gen_range(-0.6f32..0.6), t.respawn_speed));
                id += 1;
                next_drop += 6.0;
            }
            let touches = bot.update(&sim, dt);
            sim.set_touches(&touches);
            for e in sim.step(dt) {
                if let FieldEvent::BandBounce { speed, .. } = e {
                    speeds.push(speed);
                }
            }
            now += dt;
        }
    }
    assert!(speeds.len() > 100, "{} bounces", speeds.len());
    speeds.sort_by(|a, b| a.total_cmp(b));
    let median = speeds[speeds.len() / 2];
    println!("{} bounces, median {median:.3}", speeds.len());
    assert!(median >= 0.5 * t.base_ball_speed, "median bounce speed {median}");
}

/// Bots respect the v0.6.0 band limits: never hold a ball past
/// `hold_charge_time` + 0.2 s (the hold snap is at 2.0 s), and keep the width they ask
/// for below the stretch warning (85% of `max_width`), so they never snap by holding
/// or stretching. Every skill, solo Duel and a three-lane Party field.
#[test]
fn bots_never_hold_too_long_or_stretch_into_the_warning() {
    let t = Tunables::default();
    let dt = 1.0 / 60.0;
    let (mut holds, mut longest_hold, mut widest) = (0u32, 0.0f32, 0.0f32);
    for (mode, opponents) in [(Mode::Duel, vec![1u8]), (Mode::Party, vec![1, 2, 3])] {
        for skill in [0.0f32, 0.5, 1.0, 1.25] {
            for seed in 1..=3u64 {
                let layout = layout_for(mode, 0, &opponents, seed);
                let mut sim = FieldSim::new(layout, t.clone(), 0);
                let mut bot = BotController::with_tuning(BotTuning::at_skill(skill), seed);
                let mut rng = rand_pcg::Pcg64Mcg::seed_from_u64(seed ^ 0x77);
                let (mut now, mut next_drop, mut id, mut held_for) = (0.0f32, 0.5f32, 0, 0.0f32);
                while now < 60.0 {
                    if now >= next_drop {
                        sim.spawn_ball(BallEntry::drop_in(id, rng.gen_range(0.2..0.8), rng.gen_range(-0.6f32..0.6), 0.9));
                        id += 1;
                        next_drop += 3.0;
                    }
                    sim.set_touches(&bot.update(&sim, dt));
                    widest = widest.max(sim.requested_width());
                    assert!(sim.requested_width() < t.stretch_warn * t.max_width, "skill {skill}: asked for {}", sim.requested_width());
                    for e in sim.step(dt) {
                        if let FieldEvent::BandSnapped { reason, .. } = e {
                            assert_eq!(reason, SnapReason::Rate, "skill {skill} seed {seed}: bot snapped for {reason:?}");
                        }
                        if matches!(e, FieldEvent::Caught { .. }) {
                            holds += 1;
                        }
                    }
                    if sim.band_state() == BandState::Holding {
                        held_for += dt;
                        longest_hold = longest_hold.max(held_for);
                    } else {
                        held_for = 0.0;
                    }
                    now += dt;
                }
            }
        }
    }
    println!("{holds} holds, longest {longest_hold:.2} s, widest request {widest:.3}");
    assert!(holds >= 20, "only {holds} catches");
    assert!(longest_hold <= t.hold_charge_time + 0.2, "a bot held a ball for {longest_hold} s");
    assert!(widest < t.stretch_warn * t.max_width);
}

/// A controller restored from a checkpoint can carry a `fire_rate` under the 1.0 floor the firing
/// clamp uses (validation only asks for a finite, non-negative rate). It must fire at what it
/// has, not panic on reversed `clamp` bounds.
#[test]
fn bot_with_a_fire_rate_below_the_floor_does_not_panic() {
    for fire_rate in [0.0, 0.5, 0.99] {
        let tuning = BotTuning { fire_rate, catch_chance: 1.0, ..Difficulty::Normal.tuning() };
        let bot = BotController::with_tuning(tuning, 3);
        assert!(bot.validate_checkpoint().is_ok());
        let (_, _, caught, _) = solo(tuning, 7, 30.0, 3.0, None);
        assert!(caught > 0, "fire_rate {fire_rate}: the bot never held a ball, so the firing path was not reached");
    }
}
