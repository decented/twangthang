//! Academy lesson tests: for every lesson, (a) the scripted pilot doing the right thing
//! passes it within a time cap (and the total stays under the Academy's budget), (b) a
//! scripted wrong action does not pass it and shows its hint, and (c) the rhythm holds: the
//! demo copy shows what is asked before the player gets it, the ceiling rises, slow motion is
//! the handicap and never the step. Headless: a `LessonRun` driven by a pilot.

use super::academy::{lesson, Format, LESSONS};
use super::academy_pilot::{AcademyPilot, Skill};
use super::academy_run::{Hint, LessonRun, Phase, BEAT_SECS, FADE_SECS, LAG_SECS, RISE_SECS};
use twang_core::{FieldEvent, Vec2};

const DT: f32 = 1.0 / 60.0;

pub struct Played {
    pub run: LessonRun,
    pub first_count: Option<f32>,
    pub passed_at: Option<f32>,
    pub hints: Vec<Hint>,
    pub wrong: u32,
    pub missed: u32,
    pub eased: bool,
    pub replays: u32,
}

/// Play lesson `id` with `skill` for at most `secs`; stops when it passes.
pub fn play(id: u8, skill: Skill, secs: f32) -> Played {
    play_with(id, skill, secs, 0)
}

pub fn play_with(id: u8, skill: Skill, secs: f32, ease: u8) -> Played {
    play_aim(id, skill, secs, ease, None)
}

/// [`play_with`], aiming at `aim` instead of the lesson's own aim point.
pub fn play_aim(id: u8, skill: Skill, secs: f32, ease: u8, aim: Option<Vec2>) -> Played {
    let l = *lesson(id).unwrap();
    let run = LessonRun::new(l, ease);
    let mut pilot = AcademyPilot::new(skill);
    let mut p = Played { run, first_count: None, passed_at: None, hints: Vec::new(), wrong: 0, missed: 0, eased: false, replays: 0 };
    let mut t = 0.0;
    while t < secs {
        let thumbs = pilot.touches(p.run.sim(), aim.or_else(|| p.run.aim_point()), DT);
        let out = p.run.step(DT, &thumbs);
        t += DT;
        if out.counted && p.first_count.is_none() {
            p.first_count = Some(t);
        }
        if out.wrong {
            p.wrong += 1;
        }
        if out.missed {
            p.missed += 1;
        }
        if out.eased {
            p.eased = true;
        }
        if out.replay_demo {
            p.replays += 1;
        }
        if let Some(h) = p.run.hint() {
            if p.hints.last() != Some(&h) {
                p.hints.push(h);
            }
        }
        if p.run.passed() {
            p.passed_at = Some(t);
            break;
        }
    }
    p
}

/// A run with its own scripted thumbs, stepped by hand: `step(secs)` plays that long.
struct Rig {
    run: LessonRun,
    pilot: AcademyPilot,
    t: f32,
}

impl Rig {
    fn new(id: u8, skill: Skill) -> Rig {
        Rig { run: LessonRun::new(*lesson(id).unwrap(), 0), pilot: AcademyPilot::new(skill), t: 0.0 }
    }
    fn tick(&mut self) {
        let thumbs = self.pilot.touches(self.run.sim(), self.run.aim_point(), DT);
        self.run.step(DT, &thumbs);
        self.t += DT;
    }
    fn until(&mut self, cap: f32, mut done: impl FnMut(&Rig) -> bool) -> bool {
        while self.t < cap {
            if done(self) {
                return true;
            }
            self.tick();
        }
        done(self)
    }
}

/// The lessons whose right action must pass, with the most seconds each may take.
const CAPS: [(u8, f32); 9] = [(1, 12.0), (2, 12.0), (3, 20.0), (4, 30.0), (5, 12.0), (6, 14.0), (8, 26.0), (9, 26.0), (11, 30.0)];

/// The most sim seconds all eleven lessons may take together.
const BUDGET_SECS: f32 = 120.0;

#[test]
fn a_scripted_pilot_doing_the_right_thing_passes_every_lesson_within_its_cap() {
    let mut total = 0.0;
    let mut lines = Vec::new();
    for l in &LESSONS {
        let secs = if l.is_ack() {
            // Watch only: the demo plays through once, with nobody's thumbs on the screen.
            let p = play(l.id, Skill::idle(), l.demo_secs + 2.0);
            p.passed_at.unwrap_or_else(|| panic!("watch lesson {} did not end after its demo loop ({} s)", l.id, l.demo_secs))
        } else {
            let cap = CAPS.iter().find(|c| c.0 == l.id).unwrap().1;
            let p = play(l.id, l.skill, cap);
            assert!(p.passed_at.is_some(), "lesson {} ({:?}) not passed in {cap} s (count {}, hints {:?}, missed {}, phase {:?})", l.id, l.kind, p.run.count(), p.hints, p.missed, p.run.phase());
            p.passed_at.unwrap()
        };
        lines.push(format!("{:>2} {:<18} {:>5.1} s", l.id, l.title, secs));
        total += secs;
    }
    println!("Academy pilot, sim time per lesson:\n{}\ntotal {total:.1} s (budget {BUDGET_SECS} s)", lines.join("\n"));
    assert!(total <= BUDGET_SECS, "the pilot needs {total:.1} s for the Academy, over the {BUDGET_SECS} s budget");
    // Every lesson with a challenge is in the caps table.
    assert_eq!(CAPS.len(), LESSONS.iter().filter(|l| !l.is_ack()).count());
}

fn hinted(p: &Played, h: Hint) -> bool {
    p.hints.contains(&h)
}

#[test]
fn doing_nothing_passes_nothing_and_a_miss_costs_nothing() {
    // Lesson 1 waits for two thumbs: with none, no ball comes and nothing is lost.
    let p = play(1, Skill::idle(), 20.0);
    assert!(p.passed_at.is_none() && p.missed == 0 && p.run.sim().balls().is_empty());
    for (id, secs) in [(2u8, 20.0), (3, 20.0), (4, 25.0), (5, 20.0), (11, 40.0)] {
        let p = play(id, Skill::idle(), secs);
        assert!(p.passed_at.is_none() && p.run.count() == 0, "lesson {id} passed with no thumbs");
        if id != 11 {
            assert!(p.missed >= 1, "lesson {id}: balls were missed");
            assert!(hinted(&p, Hint::Retry), "lesson {id}: 'Try again'");
        }
    }
}

#[test]
fn wrong_actions_do_not_count_and_say_why() {
    // 1: a taut band bounces, it does not catch.
    let p = play(1, Skill::track(0.38, 0.5), 20.0);
    assert!(hinted(&p, Hint::WasBounce) && p.passed_at.is_none(), "{:?}", p.hints);
    // 2: a slack band catches, it does not return.
    let p = play(2, Skill::catcher(0.5), 20.0);
    assert!(hinted(&p, Hint::SpreadMore) && p.passed_at.is_none(), "{:?}", p.hints);
    // 5: a bounce is not a fire.
    let p = play(5, Skill::track(0.38, 0.5), 25.0);
    assert!(hinted(&p, Hint::CatchFirst) && p.passed_at.is_none(), "{:?}", p.hints);
    // 6: a fire before the charge is full, and a hold that goes on until the band snaps.
    let p = play(6, Skill::catcher(0.3).firing(0.7), 25.0);
    assert!(hinted(&p, Hint::HoldLonger) && p.passed_at.is_none(), "{:?}", p.hints);
    let p = play(6, Skill::catcher(1.0), 25.0);
    assert!(hinted(&p, Hint::LetGoSooner) && p.passed_at.is_none(), "{:?}", p.hints);
    // 9: a plain bounce is not a split (once the demo is over).
    let p = play(9, Skill::track(0.38, 0.5), 40.0);
    assert!(hinted(&p, Hint::PinchFirst) && p.passed_at.is_none(), "{:?}", p.hints);
}

#[test]
fn shots_that_miss_their_mark_do_not_count() {
    // 3: aimed at the wrong third ("Tilt more"): the lit third starts on the left, so aim at the far right.
    let p = play_aim(3, Skill::track(0.38, 0.4).aimed(), 11.0, 0, Some(Vec2::new(0.95, 1.0)));
    assert!(hinted(&p, Hint::TiltMore) && p.first_count.is_none(), "{:?} {}", p.hints, p.run.count());
    // 8 (the Field detector, in academy_run's judge tests): a shot neither bent nor banked says "CurveIt".
    // 11: the wrong lane (aim at the middle one; the named lane is another).
    let p = play_aim(11, Skill::track(0.38, 0.5).aimed(), 40.0, 0, Some(Vec2::new(0.5, 2.0)));
    assert!(p.hints.iter().any(|h| matches!(h, Hint::WrongLane { .. })), "{:?}", p.hints);
    assert!(p.run.count() < lesson(11).unwrap().goal);
}

#[test]
fn the_rally_starts_over_after_a_miss_and_asks_for_three_after_three_misses() {
    // One good rally of three is the lesson.
    let p = play(4, lesson(4).unwrap().skill, 60.0);
    assert!(p.passed_at.is_some() && p.run.goal() == 3);
    // Nobody home: misses reset the count, and the goal drops to three after three of them.
    let mut r = Rig::new(4, Skill::idle());
    assert_eq!(r.run.goal(), 3);
    r.until(120.0, |r| r.run.goal() < 3);
    assert_eq!(r.run.goal(), 2, "three misses make two in a row enough");
    assert_eq!(r.run.count(), 0);
}

#[test]
fn three_failures_in_a_row_ease_the_lesson_off_a_step() {
    // Lesson 1 with no thumbs down, then a taut band: ball after ball is the wrong try.
    let p = play(1, Skill::track(0.38, 0.5), 60.0);
    assert!(p.eased, "eased after three wrong tries");
    assert!(p.run.ease() >= 1);
    // Slow motion is the floor already: easing never goes under handicap 5.
    assert_eq!(p.run.sim().handicap(), 5);
    // Two wrong tries in a row ask for the demo to be shown again.
    assert!(p.replays >= 1, "wrong tries replay the demo");
}

// ─── The rhythm ──────────────────────────────────────────────────

#[test]
fn slow_motion_is_the_handicap_on_both_fields_and_the_step_is_never_scaled() {
    for l in LESSONS.iter().filter(|l| l.chapter <= 3) {
        let r = LessonRun::new(*l, 0);
        assert!(r.slow(), "lesson {}", l.id);
        assert_eq!(r.sim().handicap(), 5, "lesson {}: the player's field", l.id);
        if let Some(d) = r.demo_sim() {
            assert_eq!(d.handicap(), 5, "lesson {}: the demo's field", l.id);
        }
    }
    let r = LessonRun::new(*lesson(11).unwrap(), 0);
    assert!(!r.slow());
    assert_eq!(r.sim().handicap(), 8);
    assert_eq!(r.demo_sim().unwrap().handicap(), 8);
    // The band's time is real time: a pull of the same speed makes the same widen rate at handicap 5.
    let l = *lesson(5).unwrap();
    let mut slow = LessonRun::new(l, 0);
    let mut real = LessonRun::new(l, 0);
    real.sim_mut().set_handicap(10);
    let (mut a, mut b) = (AcademyPilot::new(l.skill), AcademyPilot::new(l.skill));
    for _ in 0..240 {
        let ta = a.touches(slow.sim(), None, DT);
        let tb = b.touches(real.sim(), None, DT);
        slow.step(DT, &ta);
        real.step(DT, &tb);
    }
    assert!((slow.sim().band_view().width - real.sim().band_view().width).abs() < 1e-4, "the band does not know about slow motion");
}

#[test]
fn a_split_lesson_runs_split_then_rises_then_solo() {
    let l = *lesson(2).unwrap();
    assert_eq!(l.format, Format::Split);
    let mut r = Rig::new(2, l.skill);
    // The start: the demo is there, the roof is at 1.0.
    assert_eq!(r.run.phase(), Phase::Split);
    assert_eq!(r.run.ceiling(), 1.0);
    assert_eq!(r.run.demo_alpha(), 1.0);
    assert!(r.run.demo_sim().is_some() && !r.run.demo_full_screen());
    // The player's first success starts the rise.
    assert!(r.until(30.0, |r| r.run.phase() == Phase::Rising), "no rise");
    assert!(!r.run.passed(), "one success in the split is not the lesson");
    let t0 = r.t;
    let mut last_ceiling = r.run.ceiling();
    let mut alpha_gone_at = None;
    while r.run.phase() == Phase::Rising {
        r.tick();
        let c = r.run.ceiling();
        assert!(c >= last_ceiling - 1e-4 && c <= 2.0 + 1e-4, "the roof only rises: {last_ceiling} -> {c}");
        last_ceiling = c;
        assert_eq!(r.run.sim().extras().ceiling.map(|c| c.min(2.0)).unwrap_or(2.0), c.min(2.0));
        if r.run.demo_alpha() <= 0.0 && alpha_gone_at.is_none() {
            alpha_gone_at = Some(r.t - t0);
        }
        assert!(r.t - t0 < 2.0, "the rise never ends");
    }
    let rise = r.t - t0;
    assert!((rise - RISE_SECS).abs() < 0.05, "the roof rises over {RISE_SECS} s, took {rise}");
    assert!((alpha_gone_at.unwrap() - FADE_SECS).abs() < 0.05, "the demo fades over {FADE_SECS} s, took {alpha_gone_at:?}");
    assert_eq!(r.run.phase(), Phase::Solo);
    assert_eq!(r.run.ceiling(), 2.0);
    assert!(r.run.demo_sim().is_none());
    // One more, alone, and it is passed; then the beat, then the next lesson is due.
    assert!(r.until(60.0, |r| r.run.passed()), "no success alone");
    assert!(r.run.beat().is_some() && !r.run.next_ready());
    let t1 = r.t;
    while !r.run.next_ready() {
        r.tick();
        assert!(r.t - t1 < BEAT_SECS + 0.2);
    }
    assert!(!r.run.chapter_complete(), "Return does not end its chapter");
}

#[test]
fn four_balls_in_the_split_and_no_success_move_on_anyway() {
    let mut r = Rig::new(1, Skill::place());
    assert!(r.until(60.0, |r| r.run.phase() == Phase::Rising), "a lost player is not trapped");
    assert_eq!(r.run.count(), 0);
    assert!(r.until(80.0, |r| r.run.phase() == Phase::Solo));
    assert!(!r.run.passed());
}

#[test]
fn the_demo_gets_the_ball_about_one_and_a_half_seconds_before_the_player() {
    for id in [1u8, 2, 3, 5, 6] {
        // Two thumbs down and nothing more (lesson 1 waits for them).
        let mut r = Rig::new(id, Skill::place());
        let (mut demo_at, mut player_at) = (None, None);
        while r.t < 12.0 && (demo_at.is_none() || player_at.is_none()) {
            r.tick();
            if demo_at.is_none() && !r.run.demo_sim().unwrap().balls().is_empty() {
                demo_at = Some(r.t);
            }
            if player_at.is_none() && !r.run.sim().balls().is_empty() {
                player_at = Some(r.t);
            }
        }
        let (d, p) = (demo_at.unwrap(), player_at.unwrap());
        assert!((p - d - LAG_SECS).abs() < 0.1, "lesson {id}: demo ball at {d}, player's at {p}");
    }
}

#[test]
fn the_catch_lesson_waits_for_two_thumbs_before_the_first_ball() {
    // Idle thumbs: the "Two thumbs down." line stays up and no ball comes, for either field.
    let mut r = Rig::new(1, Skill::idle());
    assert_eq!(r.run.pre_line(), Some("Two thumbs down."));
    r.until(5.0, |_| false);
    assert!(r.run.sim().balls().is_empty() && r.run.demo_sim().unwrap().balls().is_empty());
    assert_eq!(r.run.pre_line(), Some("Two thumbs down."));
    // Thumbs down: the line goes and the balls start.
    let mut r = Rig::new(1, lesson(1).unwrap().skill);
    assert!(r.until(5.0, |r| r.run.pre_line().is_none()));
    assert!(r.until(5.0, |r| !r.run.demo_sim().unwrap().balls().is_empty()));
}

#[test]
fn the_demo_shows_a_success_in_every_lesson_that_has_one() {
    for l in LESSONS.iter().filter(|l| l.has_demo() && !l.is_ack()) {
        // The player does nothing; the demo plays on its own until it has done the thing.
        let mut r = Rig::new(l.id, Skill::place());
        if l.format == Format::WatchThenDo {
            let mut best = 0;
            while r.run.phase() == Phase::WatchFirst {
                r.tick();
                best = best.max(r.run.demo_run().map_or(0, |d| d.count()));
                assert!(r.t < l.demo_secs + 2.0, "lesson {}: the watch never ends", l.id);
            }
            assert!(best >= 1, "lesson {}: the demo loop ({} s) shows no success", l.id, l.demo_secs);
            assert!((r.t - l.demo_secs).abs() < 0.2);
        } else {
            let done = r.until(30.0, |r| r.run.demo_run().is_some_and(|d| d.count() >= 1));
            assert!(done, "lesson {}: the demo shows no success in 30 s", l.id);
        }
    }
}

#[test]
fn watch_only_lessons_show_their_point_and_end_after_one_loop() {
    // Snaps: each of the three rounds ends in a snap (a pull too fast, a hold too long, a stretch too wide).
    let l = *lesson(7).unwrap();
    let mut r = Rig::new(7, Skill::idle());
    let mut snaps = [false; 3];
    while !r.run.passed() {
        r.tick();
        let round = r.run.demo_round();
        if r.run.demo_events().iter().any(|e| matches!(e, FieldEvent::BandSnapped { .. })) {
            snaps[round] = true;
        }
        assert!(r.t < l.demo_secs + 1.0, "never ends");
    }
    assert_eq!(snaps, [true; 3], "every round shows a snap");
    assert!((r.t - l.demo_secs).abs() < 0.3, "ends after one loop: {} s", r.t);
    assert_eq!(r.run.phase(), Phase::Watch);
    assert!(r.run.demo_full_screen() && !r.run.player_shown());
    // The hole: a ball goes in (the demo counts a sunk ball).
    let l = *lesson(10).unwrap();
    let mut r = Rig::new(10, Skill::idle());
    let mut sunk = 0;
    while !r.run.passed() {
        r.tick();
        sunk = sunk.max(r.run.demo_run().map_or(0, |d| d.count()));
        assert!(r.t < l.demo_secs + 1.0, "never ends");
    }
    assert!(sunk >= 1, "the hole lesson shows a ball going in");
    // Chapter 3 ends here, so its card follows the beat.
    while !r.run.next_ready() {
        r.tick();
    }
    assert!(r.run.chapter_complete());
}

#[test]
fn the_aim_lesson_lights_a_third_and_the_next_side_alone() {
    let mut r = Rig::new(3, lesson(3).unwrap().skill);
    assert_eq!(r.run.lit_third(), Some(0));
    assert_eq!(r.run.demo_lit_third(), Some(0));
    assert_eq!(r.run.lit_span(), Some((0.0, 1.0 / 3.0)));
    assert!(r.until(30.0, |r| r.run.phase() == Phase::Rising));
    assert_eq!(r.run.lit_third(), Some(2), "the other side is lit for the solo phase");
    assert!(r.until(60.0, |r| r.run.passed()));
}

#[test]
fn the_watch_first_lessons_play_the_demo_once_then_hand_over() {
    for id in [8u8, 9, 11] {
        let l = *lesson(id).unwrap();
        let mut r = Rig::new(id, l.skill);
        assert_eq!(r.run.phase(), Phase::WatchFirst);
        assert!(r.run.demo_full_screen() && !r.run.player_shown());
        r.tick();
        assert!(r.run.sim().balls().is_empty(), "the player's field waits");
        assert!(r.until(l.demo_secs + 2.0, |r| r.run.phase() == Phase::Solo));
        assert!(r.run.demo_sim().is_none() && r.run.player_shown());
        assert_eq!(r.run.ceiling(), 2.0);
    }
}

#[test]
fn a_closed_top_returns_the_ball_and_the_roof_is_at_the_ceiling() {
    // Aim in the split phase: the shot goes up and meets the roof at 1.0 (that is the shot judged).
    let mut r = Rig::new(3, lesson(3).unwrap().skill);
    let (mut roof_hits, mut lost, mut bounces) = (0, 0, 0);
    while r.run.phase() == Phase::Split && r.t < 20.0 {
        let thumbs = r.pilot.touches(r.run.sim(), r.run.aim_point(), DT);
        let out = r.run.step(DT, &thumbs);
        r.t += DT;
        for e in &out.events {
            match e {
                FieldEvent::WallBounce { pos, .. } if pos.y > 0.9 => {
                    assert!(pos.y <= 1.0 + 1e-3, "nothing goes above the ceiling: {pos:?}");
                    roof_hits += 1;
                }
                FieldEvent::GoalConceded { .. } => lost += 1,
                FieldEvent::BandBounce { .. } => bounces += 1,
                _ => {}
            }
        }
    }
    assert!(bounces >= 1 && roof_hits >= 1, "the ball went up and met the roof ({bounces} bounces, {roof_hits} roof hits)");
    assert_eq!(lost, 0, "a closed top never loses the ball off the top");
}
