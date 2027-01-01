//! Arcade games, driven by a scripted mid-skill bot. Also writes the difficulty table
//! to an untracked notes file for whoever judges the tuning.
use glam::Vec2;
use std::fmt::Write as _;
use twang_core::*;

const DT: f32 = 1.0 / 60.0;
const MAX_SECS: f32 = 120.0;
const SEEDS: std::ops::RangeInclusive<u64> = 1..=5;
/// "Mid" skill. The Normal bot (0.5) misses about one slow ball in ten, so most runs ended in
/// a few returns; 0.7 is a competent player: it returns a slow ball
/// reliably and loses to speed, wells and crowds.
const MID: f32 = 0.7;

#[derive(Clone, Debug, PartialEq)]
struct Run {
    score: u32,
    returns: u32,
    finished: bool,
    secs: f32,
    max_balls: usize,
    min_ceiling: f32,
    fixtures_added: u32,
    portal_exits: u32,
    pops: u32,
    /// Sum of every `Scored` event's points (must equal `score`).
    scored_sum: u32,
    /// Points at direct rock contacts and explicit wave bonuses.
    peg_points: u32,
    ring_jumps: u32,
    boards: u32,
    wells: usize,
    ring: Option<RingPath>,
}

/// The bot at `skill` that only ever bounces. The stock bot also catches and then fires
/// power shots at the top edge, which in a closed field come straight back at 2.6/s;
/// a person playing Arcade just returns the ball.
fn bouncer(skill: f32) -> BotTuning {
    BotTuning {
        catch_chance: 0.0,
        ..BotTuning::at_skill(skill)
    }
}

fn play(kind: ArcadeKind, seed: u64, skill: f32) -> Run {
    run_for(kind, seed, skill, false, false)
}

fn run_for(kind: ArcadeKind, seed: u64, skill: f32, active_only: bool, aim: bool) -> Run {
    run_game(kind.create(seed), seed, skill, active_only, aim)
}

fn run_game(mut game: Box<dyn Arcade>, seed: u64, skill: f32, active_only: bool, aim: bool) -> Run {
    let kind = game.kind();
    let mut bot = BotController::with_tuning(bouncer(skill), seed);
    let mut run = Run {
        score: 0,
        returns: 0,
        finished: false,
        secs: 0.0,
        max_balls: 0,
        min_ceiling: 2.0,
        fixtures_added: 0,
        portal_exits: 0,
        pops: 0,
        scored_sum: 0,
        peg_points: 0,
        ring_jumps: 0,
        boards: 0,
        wells: 0,
        ring: None,
    };
    let mut transit_time = 0.0;
    while !game.finished()
        && game.elapsed() - transit_time < MAX_SECS
        && game.elapsed() < 2.0 * MAX_SECS
    {
        if active_only && game.sim().balls().is_empty() && !game.pending_portals().is_empty() {
            transit_time += DT;
        }
        let mut touches = bot.update(game.sim(), DT);
        // Shatter starts in the exact centre. Aim the opening return at
        // an arrowhead, otherwise a level band just repeats the free lane.
        if aim && kind == ArcadeKind::Pegs && game.returns() == 0 {
            touches[1].y = touches[0].y + 0.05;
        }
        game.set_touches(&touches);
        game.step(DT);
        run.max_balls = run.max_balls.max(game.sim().balls().len());
        run.min_ceiling = run
            .min_ceiling
            .min(game.sim().extras().ceiling.unwrap_or(2.0));
        let impacts: Vec<Vec2> = game
            .events()
            .iter()
            .filter_map(|e| match e {
                ArcadeEvent::RockHit { pos } => Some(*pos),
                _ => None,
            })
            .collect();
        for e in game.events() {
            match e {
                ArcadeEvent::Scored { points, pos, .. } => {
                    run.scored_sum += points;
                    let clear = kind == ArcadeKind::Pegs && *points == 10
                        && game.events().iter().any(|e| matches!(e, ArcadeEvent::BoardCleared));
                    if impacts.contains(pos) || clear {
                        run.peg_points += points;
                    }
                }
                ArcadeEvent::Added { .. } => run.fixtures_added += 1,
                ArcadeEvent::PortalOut { balls, .. } => {
                    assert_eq!(*balls, 1);
                    run.portal_exits += 1;
                }
                ArcadeEvent::Popped { .. } => run.pops += 1,
                ArcadeEvent::RingMoved { .. } => run.ring_jumps += 1,
                ArcadeEvent::BoardCleared => run.boards += 1,
                _ => {}
            }
        }
    }
    run.wells = game.sim().extras().wells.len();
    run.ring = game.sim().extras().rings.first().map(|r| r.path);
    run.score = game.score();
    run.returns = game.returns();
    run.finished = game.finished();
    run.secs = game.elapsed();
    run
}

fn median(mut v: Vec<u32>) -> u32 {
    v.sort_unstable();
    v[v.len() / 2]
}

#[test]
fn mid_bot_scores_only_on_eligible_actions() {
    for kind in ArcadeKind::ALL {
        let runs: Vec<Run> = SEEDS.map(|s| play(kind, s, MID)).collect();
        // Bullseye now spends two seconds per capture without a playable ball.
        // Apply the survival check to active play. The score table retains its
        // original 120 seconds of wall time for every mode.
        let ended = if kind == ArcadeKind::Bullseye {
            SEEDS
                .filter(|s| run_for(kind, *s, MID, true, false).finished)
                .count()
        } else {
            runs.iter().filter(|r| r.finished).count()
        };
        for (i, r) in runs.iter().enumerate() {
            assert!(
                match kind {
                    ArcadeKind::Juggler => r.score == 0,
                    ArcadeKind::Pegs => r.score == r.peg_points && (r.pops == 0 || r.score > 0),
                    _ => r.score > 0,
                },
                "{}: seed {} scored {}",
                kind.name(),
                i + 1,
                r.score
            );
            assert_eq!(r.scored_sum, r.score, "{}: seed {}", kind.name(), i + 1);
            assert!(
                r.max_balls <= MAX_BALLS,
                "{}: {} balls",
                kind.name(),
                r.max_balls
            );
        }
        if !matches!(kind, ArcadeKind::Juggler | ArcadeKind::Pegs) {
            assert!(
                ended >= 3,
                "{}: only {ended} of 5 seeds ended: {runs:?}",
                kind.name()
            );
        }
    }
}

#[test]
fn pile_up_adds_fixtures_and_returns_single_balls() {
    let runs: Vec<Run> = SEEDS.map(|s| play(ArcadeKind::PileUp, s, MID)).collect();
    assert!(
        runs.iter().any(|r| r.fixtures_added >= 3),
        "never three fixtures: {runs:?}"
    );
    assert!(
        runs.iter()
            .all(|r| r.fixtures_added >= (r.returns / 2).saturating_sub(1)),
        "fixtures fell behind the returns: {runs:?}"
    );
    assert!(
        runs.iter().any(|r| r.portal_exits >= 1),
        "no portal ever returned a ball: {runs:?}"
    );
}

#[test]
fn squeeze_closes_in() {
    for seed in SEEDS {
        let r = play(ArcadeKind::Squeeze, seed, MID);
        assert!(
            r.min_ceiling < 1.5,
            "seed {seed}: ceiling only reached {}",
            r.min_ceiling
        );
        assert!(
            r.min_ceiling >= 0.96 - 1e-4,
            "seed {seed}: ceiling {}",
            r.min_ceiling
        );
    }
}

#[test]
fn pegs_pop_and_bullseye_jumps() {
    let pegs: Vec<Run> = SEEDS
        .map(|s| run_for(ArcadeKind::Pegs, s, MID, false, true))
        .collect();
    assert!(pegs.iter().all(|r| r.pops > 0), "{pegs:?}");
    let bull: Vec<Run> = SEEDS.map(|s| play(ArcadeKind::Bullseye, s, MID)).collect();
    assert!(bull.iter().any(|r| r.ring_jumps > 0), "{bull:?}");
}

#[test]
fn the_other_games_do_what_their_rules_say() {
    for seed in SEEDS {
        let r = play(ArcadeKind::Orbit, seed, 1.0);
        assert!((1..=4).contains(&r.wells), "orbit seed {seed}: {r:?}");
    }
    // A bouncer never pinches to split.
    let jug: Vec<Run> = SEEDS.map(|s| play(ArcadeKind::Juggler, s, MID)).collect();
    assert!(
        jug.iter().all(|r| r.max_balls == 1 && r.score == 0),
        "{jug:?}"
    );
    // Shatter pays direct hits and one bonus per board. Fragments can pop for free.
    let pegs: Vec<Run> = SEEDS
        .map(|s| run_for(ArcadeKind::Pegs, s, 1.0, false, true))
        .collect();
    assert!(pegs.iter().any(|r| r.boards >= 1), "{pegs:?}");
    for r in &pegs {
        assert!(r.peg_points >= 10 * r.boards, "{r:?}");
        assert_eq!(r.score, r.peg_points, "{r:?}");
    }
    // Bullseye: still, then a line from the 5th hit, then a circle from the 10th.
    let mut seen = [false; 3];
    for seed in SEEDS {
        for skill in [MID, 1.0] {
            let r = play(ArcadeKind::Bullseye, seed, skill);
            match r.ring {
                Some(RingPath::Still) => assert!(r.ring_jumps < 5, "{r:?}"),
                Some(RingPath::Line { .. }) => assert!((5..10).contains(&r.ring_jumps), "{r:?}"),
                Some(RingPath::Circle { .. }) => assert!(r.ring_jumps >= 10, "{r:?}"),
                None => assert!(!r.finished, "the entrance collapses in transit: {r:?}"),
            }
            if let Some(p) = r.ring {
                seen[match p {
                    RingPath::Still => 0,
                    RingPath::Line { .. } => 1,
                    RingPath::Circle { .. } => 2,
                }] = true;
            }
        }
    }
    assert!(seen.into_iter().any(|v| v), "no active entrances");
}

/// A band that follows the lowest ball down. With few balls in play it is pinched, so it
/// splits them.
fn follower(sim: &FieldSim) -> [Vec2; 2] {
    let (t, y) = (sim.tunables(), 0.25);
    let due = |b: &&Ball| (b.pos.y - y) / -b.vel.y;
    let next = sim.balls().iter().filter(|b| b.vel.y < 0.0 && b.pos.y > y).min_by(|a, b| due(a).total_cmp(&due(b)));
    let x = next.map_or(0.5, |b| {
        // Off the side walls on the way.
        let w = t.field_w - 2.0 * t.ball_radius;
        let u = (b.pos.x + b.vel.x * due(&b) - t.ball_radius).rem_euclid(2.0 * w);
        t.ball_radius + if u > w { 2.0 * w - u } else { u }
    });
    let half = if sim.balls().len() < 3 { 0.13 } else { 0.17 };
    let x = x.clamp(half, t.field_w - half);
    [Vec2::new(x - half, y), Vec2::new(x + half, y)]
}

/// A ball leaves play by being conceded, or through a portal, and no other way: however long
/// it stays up, it is the same ball, moves only as far as it flies, and comes back.
/// Half-speed balls, because those stay up longest.
#[test]
fn no_ball_is_ever_taken_out_of_play() {
    const H: f32 = 1.0 / 120.0;
    const TOUCHED: fn(&ArcadeEvent) -> [Option<BallId>; 2] = |e| match e {
        ArcadeEvent::Field(FieldEvent::BandBounce { id, .. } | FieldEvent::Fired { id, .. } | FieldEvent::Caught { id, .. }) => [Some(*id), None],
        ArcadeEvent::Field(FieldEvent::Split { parent, child, .. }) => [Some(*parent), Some(*child)],
        _ => [None, None],
    };
    let mut longest = 0.0f32;
    for kind in ArcadeKind::ALL {
        for seed in 1..=3 {
            let mut g = kind.create(seed);
            g.set_handicap(5);
            let mut was: Vec<(BallId, Vec2, f32, bool, f32)> = vec![];
            while !g.finished() && g.elapsed() < 60.0 {
                let touches = follower(g.sim());
                g.set_touches(&touches);
                g.step(H);
                // A hit target of Bullseye's collapses and takes the ball in, for a fresh one.
                let gone = |id| g.events().iter().any(|e| matches!(e, ArcadeEvent::Collapsed { .. }) || matches!(e,
                    ArcadeEvent::Field(FieldEvent::GoalConceded { id: i, .. } | FieldEvent::PortalSunk { ball: i, .. }) if *i == id));
                let mut now = vec![];
                for b in g.sim().balls() {
                    let touched = b.is_held() || g.events().iter().any(|e| TOUCHED(e).contains(&Some(b.id)));
                    let age = was.iter().find(|w| w.0 == b.id).filter(|_| !touched).map_or(0.0, |w| w.4 + H);
                    longest = longest.max(age);
                    now.push((b.id, b.pos, b.vel.length(), touched, age));
                }
                for &(id, pos, speed, touched, _) in &was {
                    match now.iter().find(|n| n.0 == id) {
                        None => assert!(gone(id), "{} {seed}: ball {id} went at {:.2} {:?}", kind.name(), g.elapsed(), g.events()),
                        Some(n) if touched || n.3 => {}
                        // A rock may push it out by a hair.
                        Some(n) => assert!(pos.distance(n.1) < speed.max(n.2) * H + 0.02, "{} {seed}: {pos} to {}", kind.name(), n.1),
                    }
                }
                was = now;
            }
        }
    }
    assert!(longest > 10.0 && longest < 40.0, "longest away {longest}");
}

#[test]
fn the_same_seed_and_inputs_give_the_same_run() {
    for kind in ArcadeKind::ALL {
        for seed in [1u64, 4] {
            assert_eq!(
                play(kind, seed, MID),
                play(kind, seed, MID),
                "{} seed {seed}",
                kind.name()
            );
        }
        // Shatter deliberately uses a fixed opening and wave sequence.
        if kind == ArcadeKind::Pegs {
            continue;
        }
        assert!(
            (1..=5u64).any(|s| play(kind, s, MID) != play(kind, s + 100, MID)),
            "{}",
            kind.name()
        );
    }
}

#[test]
fn keys_are_unique_and_round_trip() {
    for k in ArcadeKind::ALL {
        assert_eq!(ArcadeKind::from_key(k.key()), Some(k));
        assert!(!k.name().is_empty() && !k.rule().is_empty());
        assert_eq!(k.create(1).kind(), k);
    }
    assert_eq!(ArcadeKind::from_key("nope"), None);
    let mut keys: Vec<_> = ArcadeKind::ALL.iter().map(|k| k.key()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 8);
}

/// Writes the scores table. Not an assertion of difficulty: the session reads the file.
#[test]
fn write_the_bot_score_table() {
    let mut out = String::new();
    writeln!(
        out,
        "# Arcade bot scores (generated by `cargo test -p twang-core --test arcade`)\n"
    )
    .unwrap();
    writeln!(out, "Scripted `BotController`, dt 1/60, up to {MAX_SECS} s of play. Mid skill = {MID} (see `MID` in tests/arcade.rs).").unwrap();
    writeln!(
        out,
        "Returns are shown separately. A bounce-only bot cannot earn Juggler points."
    )
    .unwrap();
    writeln!(out, "`ended` = a goal was conceded (the run is over); otherwise the bot survived the whole {MAX_SECS} s.\n").unwrap();
    writeln!(out, "## Mid skill ({MID})\n").unwrap();
    writeln!(
        out,
        "| game | seed | points | returns | time (s) | ended | notes |"
    )
    .unwrap();
    writeln!(out, "|---|---|---|---|---|---|---|").unwrap();
    let mut bests = Vec::new();
    for kind in ArcadeKind::ALL {
        let mut best = 0;
        for seed in SEEDS {
            let r = play(kind, seed, MID);
            best = best.max(r.score);
            let note = match kind {
                ArcadeKind::Squeeze => format!("lowest ceiling {:.2}", r.min_ceiling),
                ArcadeKind::PileUp => format!(
                    "{} fixtures, {} single-ball portal exits",
                    r.fixtures_added, r.portal_exits
                ),
                ArcadeKind::Juggler => format!("most balls {}", r.max_balls),
                ArcadeKind::Pegs => format!("{} asteroids shattered", r.pops),
                ArcadeKind::Bullseye => format!("{} ring jumps", r.ring_jumps),
                _ => String::new(),
            };
            writeln!(
                out,
                "| {} | {} | {} | {} | {:.1} | {} | {} |",
                kind.name(),
                seed,
                r.score,
                r.returns,
                r.secs,
                if r.finished { "yes" } else { "no" },
                note
            )
            .unwrap();
        }
        bests.push((kind, best));
    }
    let total: u64 = bests.iter().map(|(_, best)| u64::from(*best)).sum();
    writeln!(out, "\n## Sum of eight bests, mid bot, seeds 1-5 = {total}").unwrap();
    writeln!(
        out,
        "\nNo manual split or deliberate aim. Shares describe this input only.\n"
    )
    .unwrap();
    for (kind, best) in bests {
        writeln!(
            out,
            "- {} {best} ({:.1}%)",
            kind.name(),
            100.0 * f64::from(best) / total.max(1) as f64
        )
        .unwrap();
    }
    writeln!(out, "\n## Summary by skill (seeds 1-5)\n").unwrap();
    writeln!(
        out,
        "| game | skill | median points | min | max | seeds ended |"
    )
    .unwrap();
    writeln!(out, "|---|---|---|---|---|---|").unwrap();
    for kind in ArcadeKind::ALL {
        for skill in [0.0f32, MID, 1.0] {
            let runs: Vec<Run> = SEEDS.map(|s| play(kind, s, skill)).collect();
            let scores: Vec<u32> = runs.iter().map(|r| r.score).collect();
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {}/5 |",
                kind.name(),
                skill,
                median(scores.clone()),
                scores.iter().min().unwrap(),
                scores.iter().max().unwrap(),
                runs.iter().filter(|r| r.finished).count()
            )
            .unwrap();
        }
    }
    writeln!(
        out,
        "\n## Additional controls, separate from the elapsed-time scores above"
    )
    .unwrap();
    writeln!(
        out,
        "\n| case | seed | score | returns | elapsed s | pops | ended |"
    )
    .unwrap();
    writeln!(out, "|---|---|---|---|---|---|---|").unwrap();
    for seed in SEEDS {
        let level = play(ArcadeKind::Pegs, seed, 1.0);
        let aimed = run_for(ArcadeKind::Pegs, seed, 1.0, false, true);
        assert_eq!((level.pops, level.score), (0, 0));
        assert!(aimed.pops > 0 && aimed.score == aimed.peg_points);
        for (label, r) in [
            ("Shatter standard hard bot", level),
            ("Shatter aimed first return", aimed),
            (
                "Bullseye mid, 120 active s",
                run_for(ArcadeKind::Bullseye, seed, MID, true, false),
            ),
        ] {
            writeln!(
                out,
                "| {label} | {seed} | {} | {} | {:.1} | {} | {} |",
                r.score, r.returns, r.secs, r.pops, r.finished
            )
            .unwrap();
        }
    }
    let mut straight = ArcadeKind::Pegs.create(1);
    straight.set_touches(&[Vec2::new(0.14, 0.33), Vec2::new(0.86, 0.33)]);
    let mut pops = 0;
    for frame in 1..=60 * 1200 {
        straight.step(DT);
        pops += straight
            .events()
            .iter()
            .filter(|e| matches!(e, ArcadeEvent::Popped { .. }))
            .count();
        if frame == 60 * 120 || frame == 60 * 1200 || straight.finished() {
            writeln!(
                out,
                "| Shatter stationary horizontal | 1 | {} | {} | {:.1} | {pops} | {} |",
                straight.score(),
                straight.returns(),
                straight.elapsed(),
                straight.finished()
            )
            .unwrap();
        }
        if straight.finished() {
            break;
        }
    }
    assert!(!straight.finished() && straight.returns() >= 300);
    assert_eq!((pops, straight.score()), (0, 0));
    paired_pile_up(&mut out);
    // Written to the build's scratch folder, never into the source tree.
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("arcade-bot-scores.md");
    std::fs::write(&path, out).expect("write the scores table");
    println!("arcade scores table: {}", path.display());
}

/// Historical control recorded before adding the extra placement area.
/// Also rerun full gravity with today's placement to isolate its effect.
fn paired_pile_up(out: &mut String) {
    const ARCHIVED: [(u32, u32, f32); 25] = [
        (41, 19, 65.2),
        (16, 8, 28.3),
        (2, 2, 10.7),
        (35, 13, 47.1),
        (15, 10, 35.4),
        (25, 15, 46.9),
        (25, 12, 45.3),
        (25, 12, 49.9),
        (39, 13, 43.3),
        (45, 17, 57.3),
        (48, 18, 61.1),
        (7, 4, 15.7),
        (7, 4, 18.8),
        (16, 11, 41.5),
        (15, 9, 31.6),
        (21, 8, 32.2),
        (58, 12, 47.1),
        (14, 9, 32.6),
        (7, 7, 27.7),
        (18, 8, 36.7),
        (25, 11, 37.9),
        (7, 6, 25.8),
        (26, 10, 40.9),
        (36, 16, 53.8),
        (5, 3, 12.9),
    ];
    let mut original = Tunables::default();
    let gravity = original.well_gravity;
    original.well_gravity *= PileUp::WELL_DIVISOR;
    assert_eq!(original.well_gravity / PileUp::WELL_DIVISOR, gravity);
    writeln!(
        out,
        "\n## Paired mid bot, 120 elapsed seconds, points / returns / seconds\n"
    )
    .unwrap();
    writeln!(out, "| seed | Archived Pile-up | Squeeze | Full gravity + fallback | Pile-up after |").unwrap();
    writeln!(out, "|---|---|---|---|---|").unwrap();
    for group in [1..=5, 6..=25] {
        let mut scores = [Vec::new(), Vec::new(), Vec::new()];
        for seed in group.clone() {
            let before = ArcadeKind::PileUp.create_with(seed, original.clone());
            let runs = [
                play(ArcadeKind::Squeeze, seed, MID),
                run_game(before, seed, MID, false, false),
                play(ArcadeKind::PileUp, seed, MID),
            ];
            let (points, returns, secs) = ARCHIVED[seed as usize - 1];
            write!(out, "| {seed} | {points} / {returns} / {secs:.1} |").unwrap();
            for (column, r) in scores.iter_mut().zip(runs) {
                column.push(r.score);
                write!(out, " {} / {} / {:.1} |", r.score, r.returns, r.secs).unwrap();
            }
            writeln!(out).unwrap();
        }
        let archived = median(group.clone().map(|seed| ARCHIVED[seed as usize - 1].0).collect());
        let [squeeze, before, after] = scores.map(median);
        writeln!(
            out,
            "| upper median points {group:?} | {archived} | {squeeze} | {before} | {after} |"
        )
        .unwrap();
    }
}
