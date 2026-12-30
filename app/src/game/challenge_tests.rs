//! Climb challenge tests: the scripted pilot passes every challenge level inside its
//! clock, doing nothing fails it, and the slips, tiers and wrong tries behave as the
//! module doc says. Headless: a `ChallengeRun` driven by an `AcademyPilot`.

use super::academy_pilot::{AcademyPilot, Skill};
use super::challenge::*;
use super::levels::{self, Level};
use twang_core::{FieldExtras, FixedWell, TargetRing, Vec2};

const DT: f32 = 1.0 / 60.0;

/// Play `run` with `pilot` until it is over or `secs` pass; `aim` overrides the pilot's aim point.
fn play(run: &mut ChallengeRun, pilot: &mut AcademyPilot, secs: f32, aim: Option<Vec2>) {
    let mut t = 0.0;
    while t < secs && run.standing() == Standing::Running {
        let th = pilot.touches(run.run().sim(), aim.or_else(|| run.aim_point()), DT);
        run.step(DT, &th);
        t += DT;
    }
}

fn challenges() -> impl Iterator<Item = (&'static Level, &'static ChallengeSpec)> {
    levels::levels()
        .iter()
        .filter_map(|l| l.as_challenge().map(|c| (l, c)))
}

/// The most a challenge can take: its clock, or for Survive the time to survive and a margin.
fn cap(c: &ChallengeSpec) -> f32 {
    if c.kind == ChallengeKind::Survive {
        c.goal as f32 + 5.0
    } else {
        c.secs
    }
}

#[test]
fn the_scripted_pilot_passes_every_challenge_level_inside_its_clock_on_every_tier() {
    assert_eq!(challenges().count(), 18);
    for (l, c) in challenges() {
        for slips in 0..3u8 {
            let mut run = ChallengeRun::frozen_at(c.clone(), slips);
            let mut pilot = run.pilot();
            let limit = if c.kind == ChallengeKind::Survive {
                cap(c)
            } else {
                c.at_slips(slips).1
            };
            play(&mut run, &mut pilot, limit + 1.0, None);
            if matches!(c.kind, ChallengeKind::BumperBank | ChallengeKind::Curve) {
                assert_eq!(run.count(), run.goal(), "level {} tier {}", l.n, slips);
            }
            assert_eq!(
                run.standing(),
                Standing::Passed,
                "level {} ({:?}) on tier {}: {:?} after {:.1} s of {:.1}, count {}/{}",
                l.n,
                c.kind,
                3 - slips,
                run.standing(),
                run.elapsed,
                limit,
                run.count(),
                run.goal()
            );
            assert!(
                run.elapsed <= limit + 0.1,
                "level {} took {:.1} s of {limit:.1}",
                l.n,
                run.elapsed
            );
        }
    }
}

#[test]
fn doing_nothing_fails_every_challenge_level() {
    for (l, c) in challenges() {
        let mut run = ChallengeRun::new(c.clone());
        let mut pilot = AcademyPilot::new(Skill::idle());
        play(&mut run, &mut pilot, cap(c) * 1.3 + 30.0, None);
        let want = if c.kind == ChallengeKind::Survive {
            Standing::OutOfLives
        } else {
            Standing::TimedOut
        };
        assert_eq!(
            run.standing(),
            want,
            "level {} ({:?}): count {}/{}",
            l.n,
            c.kind,
            run.count(),
            run.goal()
        );
        assert!(run.count() < run.goal());
    }
}

/// An idle player on Targets loses the ball: that is a slip, and the next tier is a smidge easier.
#[test]
fn a_lost_ball_is_a_slip_that_drops_a_tier_and_eases_the_rest() {
    let c = levels::level(8).as_challenge().unwrap().clone();
    assert_eq!(c.kind, ChallengeKind::Targets);
    let mut run = ChallengeRun::new(c.clone());
    assert_eq!((run.tier(), run.stars(), run.slips), (3, 3, 0));
    let r0 = run.run().sim().extras().rings[0].radius;
    let mut pilot = AcademyPilot::new(Skill::idle());
    let mut t = 0.0;
    while run.slips == 0 && t < 40.0 {
        let th = pilot.touches(run.run().sim(), None, DT);
        run.step(DT, &th);
        t += DT;
    }
    assert_eq!(
        (run.slips, run.tier(), run.stars()),
        (1, 2, 2),
        "the first ball past the band is a slip"
    );
    assert!(run.misses >= 1);
    let (speed, secs, ring) = c.at_slips(1);
    assert!(
        (speed / c.speed - 0.95).abs() < 1e-5
            && (secs / c.secs - 1.10).abs() < 1e-5
            && (ring - 1.06).abs() < 1e-5
    );
    assert!(
        (run.run().sim().extras().rings[0].radius / r0 - 1.06).abs() < 1e-4,
        "rings 6% bigger"
    );
    assert!(run.secs_left() > c.secs - t, "10% more time was added");
    // Two more and it is on the last tier; never lower.
    while run.slips < 2 && t < 120.0 {
        let th = pilot.touches(run.run().sim(), None, DT);
        run.step(DT, &th);
        t += DT;
    }
    while t < 90.0 && run.standing() == Standing::Running {
        let th = pilot.touches(run.run().sim(), None, DT);
        run.step(DT, &th);
        t += DT;
    }
    assert_eq!((run.slips, run.tier(), run.stars()), (2, 1, 1));
}

#[test]
fn the_stars_are_the_tier_it_ended_on() {
    let c = levels::level(6).as_challenge().unwrap().clone();
    for slips in 0..3u8 {
        let mut run = ChallengeRun::frozen_at(c.clone(), slips);
        let mut pilot = run.pilot();
        play(&mut run, &mut pilot, 60.0, None);
        assert_eq!(run.standing(), Standing::Passed);
        assert_eq!((run.tier(), run.stars()), (3 - slips, 3 - slips));
    }
}

/// Survive has three lives; the last ball lost ends it, and the tiers stop at one star.
#[test]
fn survive_gives_three_lives() {
    let c = levels::level(18).as_challenge().unwrap().clone();
    assert_eq!(c.kind, ChallengeKind::Survive);
    let mut run = ChallengeRun::new(c);
    assert_eq!(run.lives(), SURVIVE_LIVES);
    let mut pilot = AcademyPilot::new(Skill::idle());
    let mut seen = vec![run.lives()];
    let mut t = 0.0;
    while run.standing() == Standing::Running && t < 120.0 {
        let th = pilot.touches(run.run().sim(), None, DT);
        run.step(DT, &th);
        t += DT;
        if seen.last() != Some(&run.lives()) {
            seen.push(run.lives());
        }
    }
    assert_eq!(seen, vec![3, 2, 1, 0]);
    assert_eq!(run.standing(), Standing::OutOfLives);
    assert_eq!(run.tier(), 1);
}

/// A shot out through the wrong segment is a slip (Precision), and so is a power-shot
/// attempt that is not one.
#[test]
fn a_wrong_try_is_a_slip_too() {
    // Precision aimed at the far corner, away from the lit gap most of the time.
    let c = levels::level(13).as_challenge().unwrap().clone();
    assert_eq!(c.kind, ChallengeKind::Precision);
    let mut run = ChallengeRun::new(c);
    let mut pilot = AcademyPilot::new(Skill::catcher(0.4).firing(0.7).aimed());
    play(&mut run, &mut pilot, 40.0, Some(Vec2::new(0.02, 2.0)));
    assert!(
        run.slips >= 1,
        "tilting to the corner misses the lit gap: {:?}",
        run.standing()
    );
    // Power: a slow fire is not a power shot.
    let c = levels::level(6).as_challenge().unwrap().clone();
    let mut run = ChallengeRun::new(c);
    let mut pilot = AcademyPilot::new(Skill::catcher(0.4).firing(0.5));
    play(&mut run, &mut pilot, 30.0, None);
    assert!(run.slips >= 1 && run.count() < run.goal());
}

/// Curve: a ring hit that nothing bent is not a goal, and it is a slip.
#[test]
fn a_curve_ring_needs_a_bend_or_a_bank() {
    let ex = FieldExtras {
        wells: vec![FixedWell {
            pos: Vec2::new(0.5, 1.15),
        }],
        rings: vec![TargetRing::still(0, Vec2::new(0.8, 1.6), 0.1)],
        ..FieldExtras::default()
    };
    let mut spec = ChallengeSpec::new(ChallengeKind::Curve);
    spec.goal = 1;
    spec.secs = 60.0;
    spec.extras = ex;
    // Straight at the ring, far from the well: nothing bends it.
    let mut run = ChallengeRun::new(spec.clone());
    let mut pilot = AcademyPilot::new(Skill::track(0.38, 0.5).aimed());
    play(&mut run, &mut pilot, 25.0, Some(Vec2::new(0.8, 1.6)));
    assert_eq!(run.count(), 0, "an unbent hit does not count");
    assert!(run.slips >= 1, "and it is a slip");
    // The pilot that curves its shot passes.
    let mut run = ChallengeRun::new(spec);
    let mut pilot = run.pilot();
    play(&mut run, &mut pilot, 60.0, None);
    assert!(run.count() <= 1);
}

/// Rally: every bounce speeds the ball up, and a miss starts the count over.
#[test]
fn a_rally_speeds_up_and_a_miss_starts_it_over() {
    let c = levels::level(3).as_challenge().unwrap().clone();
    assert!(c.rally_gain > 0.0);
    let mut run = ChallengeRun::new(c.clone());
    let mut pilot = run.pilot();
    let mut speeds = Vec::new();
    let mut last = 0;
    while run.standing() == Standing::Running && run.elapsed < 60.0 {
        let th = pilot.touches(run.run().sim(), run.aim_point(), DT);
        run.step(DT, &th);
        if run.count() != last {
            last = run.count();
            if let Some(b) = run.run().sim().balls().first() {
                speeds.push(b.vel.length());
            }
        }
    }
    assert!(speeds.len() >= 4);
    assert!(
        speeds.last().unwrap() > &(speeds[0] * 1.03),
        "faster as it goes on: {speeds:?}"
    );
    assert!(speeds.iter().all(|s| *s <= c.rally_cap + 0.02));
    // Idle: the count never gets anywhere (each miss resets it).
    let mut run = ChallengeRun::new(c);
    let mut idle = AcademyPilot::new(Skill::idle());
    play(&mut run, &mut idle, 30.0, None);
    assert_eq!(run.count(), 0);
}

#[test]
fn moving_rings_follow_their_paths_and_get_hit() {
    let l = levels::level(43);
    let c = l.as_challenge().unwrap();
    assert!(c
        .extras
        .rings
        .iter()
        .any(|r| !matches!(r.path, twang_core::RingPath::Still)));
    let mut run = ChallengeRun::new(c.clone());
    let p0: Vec<Vec2> = run.run().sim().rings_at(0.0).iter().map(|r| r.1).collect();
    let mut pilot = run.pilot();
    play(&mut run, &mut pilot, 3.0, None);
    let now: Vec<Vec2> = run
        .run()
        .sim()
        .rings_at(run.run().sim().time())
        .iter()
        .map(|r| r.1)
        .collect();
    assert!(
        p0.iter().zip(&now).any(|(a, b)| (*a - *b).length() > 0.02),
        "a ring moved"
    );
}

#[test]
fn every_challenge_reads_in_one_line_and_names_its_skill() {
    for (l, c) in challenges() {
        let line = c.goal_line();
        assert!(
            line.len() > 12 && !line.contains('\n'),
            "level {}: {line}",
            l.n
        );
        assert!(c.kind.how().contains("Academy"), "{:?}", c.kind);
        assert_eq!(
            c.lesson().goal,
            if c.kind == ChallengeKind::Targets {
                c.extras.rings.len() as u8
            } else {
                c.goal
            }
        );
    }
    assert_eq!(ChallengeKind::ALL.len(), 9);
}

/// A perfect player must be able to earn 3 stars: the par is at least 10% over the scripted
/// pilot's time, the tiers' pars lengthen and leave the 1-star tier some time, and Survive,
/// which lasts as long as it lasts, has none.
#[test]
fn every_challenge_has_a_par_a_perfect_player_makes() {
    for (l, c) in challenges() {
        if c.kind == ChallengeKind::Survive {
            assert_eq!((c.par, c.par_at(0)), (0.0, None), "level {}", l.n);
        } else {
            let mut run = ChallengeRun::frozen_at(c.clone(), 0);
            let mut pilot = run.pilot();
            play(&mut run, &mut pilot, c.secs + 1.0, None);
            assert_eq!(run.standing(), Standing::Passed, "level {}", l.n);
            assert!(
                c.par >= run.elapsed * 1.1,
                "level {}: par {:.1} s against a clean {:.1} s",
                l.n,
                c.par,
                run.elapsed
            );
            let (p3, p2) = (c.par_at(0).unwrap(), c.par_at(1).unwrap());
            assert!(
                p2 > p3 && c.par_at(2).is_none(),
                "level {}: the 2-star par is looser, the 1-star tier has none",
                l.n
            );
            assert!(
                p2 < c.secs,
                "level {}: the 2-star par {p2:.1} s is inside the time limit {:.1} s",
                l.n,
                c.secs
            );
        }
        // Played live, as in the game, the perfect player takes 3 stars.
        let mut run = ChallengeRun::new(c.clone());
        let mut pilot = run.pilot();
        play(&mut run, &mut pilot, c.secs.max(cap(c)) + 1.0, None);
        assert_eq!(
            (run.standing(), run.slips, run.stars()),
            (Standing::Passed, 0, 3),
            "level {} ({:?}) live: {} s, {} misses",
            l.n,
            c.kind,
            run.elapsed,
            run.misses
        );
    }
}

/// Passing par is a slip, once for each tier that has a par: with nothing else going wrong the
/// run goes to tier 2 at the par, to tier 1 at the looser par, and no further.
#[test]
fn passing_par_is_a_slip_once_per_tier_and_nothing_else_is_lost() {
    let mut c = levels::level(3).as_challenge().unwrap().clone();
    assert_eq!(c.kind, ChallengeKind::Rally);
    c.goal = 60;
    c.secs = 300.0;
    c.par = 4.0;
    let mut run = ChallengeRun::new(c.clone());
    let mut pilot = run.pilot();
    assert_eq!((run.par(), run.stars()), (Some(4.0), 3));
    play(&mut run, &mut pilot, 3.9, None);
    assert_eq!(
        (run.slips, run.par_slips, run.stars()),
        (0, 0, 3),
        "inside the par"
    );
    let secs_left = run.secs_left();
    let mut slipped = 0;
    while run.elapsed < 4.2 {
        let th = pilot.touches(run.run().sim(), run.aim_point(), DT);
        let out = run.step(DT, &th);
        slipped += out.par_slip as u32;
    }
    assert_eq!(
        (slipped, run.slips, run.par_slips, run.misses, run.stars()),
        (1, 1, 1, 0, 2),
        "the par clock is a slip, not a lost ball"
    );
    assert!(
        run.secs_left() > secs_left - 0.4 + c.secs * TIER_TIME_STEP * 0.9,
        "a slip adds its time"
    );
    assert!(
        (run.par().unwrap() - 4.0 * (1.0 + PAR_STEP)).abs() < 1e-4,
        "the next tier's par is looser"
    );
    while run.elapsed < 6.0 {
        let th = pilot.touches(run.run().sim(), run.aim_point(), DT);
        let out = run.step(DT, &th);
        slipped += out.par_slip as u32;
    }
    assert_eq!(
        (slipped, run.slips, run.par_slips, run.stars(), run.par()),
        (2, 2, 2, 1, None),
        "the last tier has no par"
    );
    play(&mut run, &mut pilot, 40.0, None);
    assert_eq!(
        (run.slips, run.par_slips, run.stars()),
        (2, 2, 1),
        "no more slips"
    );
}

/// A lost ball and the par clock are both slips, and they add up: a ball lost then the par.
#[test]
fn a_lost_ball_and_the_par_clock_add_up() {
    let mut c = levels::level(8).as_challenge().unwrap().clone();
    assert_eq!(c.kind, ChallengeKind::Targets);
    c.par = 3.0;
    c.secs = 120.0;
    let mut run = ChallengeRun::new(c);
    let mut idle = AcademyPilot::new(Skill::idle());
    let mut t = 0.0;
    while run.slips < 2 && t < 100.0 {
        let th = idle.touches(run.run().sim(), None, DT);
        run.step(DT, &th);
        t += DT;
    }
    assert_eq!((run.slips, run.stars()), (2, 1));
    assert!(
        run.par_slips >= 1 && run.misses >= 1,
        "par slips {} and misses {}",
        run.par_slips,
        run.misses
    );
}

/// A won challenge is not over until the ball that won it is gone: off the top, or in a rally at
/// the back wall. The clock and the stars stay as they were when the last one counted.
#[test]
fn a_win_waits_for_the_last_ball_to_leave_the_field() {
    for (l, c) in challenges() {
        let mut run = ChallengeRun::frozen_at(c.clone(), 2);
        let mut pilot = run.pilot();
        play(&mut run, &mut pilot, cap(c) * 1.3 + 5.0, None);
        assert_eq!(run.standing(), Standing::Passed, "level {}", l.n);
        let (won_at, stars) = (run.elapsed, run.stars());
        let flying: Vec<_> = run.run().sim().balls().iter().map(|b| b.id).collect();
        match c.kind {
            // The time is up, or the last ball has already gone out through the lit gap.
            ChallengeKind::Survive => assert!(run.settled(), "level {}", l.n),
            ChallengeKind::Precision => {}
            _ => assert!(!run.settled() && !flying.is_empty(), "level {} ({:?}) ended with the ball on the field", l.n, c.kind),
        }
        let mut t = 0.0;
        while !run.settled() && t < FOLLOW_MAX + 1.0 {
            let th = pilot.touches(run.run().sim(), run.aim_point(), DT);
            run.step(DT, &th);
            t += DT;
        }
        assert!(run.settled(), "level {} ({:?}) never ends", l.n, c.kind);
        // (A ball can come back off the level's own bumper: then the limit ends it.)
        let limit = t >= FOLLOW_MAX - DT;
        assert!(!limit || !c.extras.bumpers.is_empty(), "level {} ({:?}) ran to the limit", l.n, c.kind);
        if !limit && !matches!(c.kind, ChallengeKind::Survive | ChallengeKind::Rally) {
            assert!(flying.iter().all(|&id| run.run().sim().ball(id).is_none()), "level {} ({:?})", l.n, c.kind);
        }
        assert_eq!((run.standing(), run.elapsed, run.stars()), (Standing::Passed, won_at, stars), "level {}", l.n);
    }
}

/// Running out of time (or lives) has nothing to wait for.
#[test]
fn a_loss_ends_at_once() {
    for (l, c) in challenges() {
        let mut run = ChallengeRun::new(c.clone());
        play(&mut run, &mut AcademyPilot::new(Skill::idle()), cap(c) * 1.3 + 30.0, None);
        assert!(run.standing() != Standing::Passed && run.settled(), "level {}", l.n);
    }
}
