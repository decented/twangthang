//! The six training drills as one type the screens can hold.
//!
//! `DrillKind::create` hands back a `Box<dyn Drill>`, which hides the extras the
//! HUD draws (the Fire targets, the Snap meter, the lit Lanes lane, the Handicap level), so the app keeps the
//! concrete controllers in [`AnyDrill`] and reaches the shared part through
//! [`AnyDrill::drill`].

use twang_core::{BotController, BotTuning, CatchDrill, Drill, DrillKind, FireDrill, HandicapDrill, LanesDrill, SnapDrill, SplitDrill, Target, Tunables};

pub enum AnyDrill {
    Catch(CatchDrill),
    Fire(FireDrill),
    Snap(SnapDrill),
    Split(SplitDrill),
    Lanes(LanesDrill),
    Handicap(HandicapDrill),
}

impl AnyDrill {
    pub fn new(kind: DrillKind, seed: u64, tunables: Tunables) -> AnyDrill {
        match kind {
            DrillKind::Catch => AnyDrill::Catch(CatchDrill::with_tunables(seed, tunables)),
            DrillKind::Fire => AnyDrill::Fire(FireDrill::with_tunables(seed, tunables)),
            DrillKind::Snap => AnyDrill::Snap(SnapDrill::with_tunables(seed, tunables)),
            DrillKind::Split => AnyDrill::Split(SplitDrill::with_tunables(seed, tunables)),
            DrillKind::Lanes => AnyDrill::Lanes(LanesDrill::with_tunables(seed, tunables)),
            DrillKind::Handicap => AnyDrill::Handicap(HandicapDrill::with_tunables(seed, tunables)),
        }
    }

    pub fn drill(&self) -> &dyn Drill {
        match self {
            AnyDrill::Catch(d) => d,
            AnyDrill::Fire(d) => d,
            AnyDrill::Snap(d) => d,
            AnyDrill::Split(d) => d,
            AnyDrill::Lanes(d) => d,
            AnyDrill::Handicap(d) => d,
        }
    }

    pub fn drill_mut(&mut self) -> &mut dyn Drill {
        match self {
            AnyDrill::Catch(d) => d,
            AnyDrill::Fire(d) => d,
            AnyDrill::Snap(d) => d,
            AnyDrill::Split(d) => d,
            AnyDrill::Lanes(d) => d,
            AnyDrill::Handicap(d) => d,
        }
    }

    pub fn kind(&self) -> DrillKind {
        self.drill().kind()
    }

    /// Fire: the three target zones on the top edge, where they are now.
    pub fn targets(&self) -> Option<[Target; 3]> {
        match self {
            AnyDrill::Fire(d) => Some(d.targets()),
            _ => None,
        }
    }

    /// Snap: (widen rate, snap rate) in units per second.
    pub fn snap_meter(&self) -> Option<(f32, f32)> {
        match self {
            AnyDrill::Snap(d) => Some((d.widen_rate(), d.snap_rate())),
            _ => None,
        }
    }

    /// Lanes: the lit lane (from the left) and the x span of each of the three lanes.
    pub fn lanes(&self) -> Option<(usize, [(f32, f32); LanesDrill::LANES])> {
        match self {
            AnyDrill::Lanes(d) => Some((d.target(), std::array::from_fn(|i| d.lane_span(i)))),
            _ => None,
        }
    }

    /// Handicap challenge: the drill itself (level, returns toward the next step, result).
    pub fn handicap(&self) -> Option<&HandicapDrill> {
        match self {
            AnyDrill::Handicap(d) => Some(d),
            _ => None,
        }
    }

    /// Catch: how fast the next ball drops (units per second).
    pub fn drop_speed(&self) -> Option<f32> {
        match self {
            AnyDrill::Catch(d) => Some(d.drop_speed()),
            _ => None,
        }
    }

    /// Seconds elapsed of the minute.
    pub fn elapsed(&self) -> f32 {
        self.kind().secs() - self.drill().time_left()
    }
}

/// A stand-in player for demos, screenshots and `--autoplay`: the game's own bot at
/// skill 1.0 that always tries to catch what it can reach. Not a good drill player
/// (it aims at random), but it scores in Catch, Fire and Snap.
pub fn demo_bot(seed: u64) -> BotController {
    let mut t = BotTuning::at_skill(1.0);
    t.catch_chance = 1.0;
    t.catch_max_speed = 2.6;
    BotController::with_tuning(t, seed)
}

/// How a drill is introduced: what to do, and why it matters (one or two sentences each).
pub struct DrillInfo {
    pub name: &'static str,
    pub tagline: &'static str,
    pub what: &'static str,
    pub why: &'static str,
    /// What the score counts.
    pub scoring: &'static str,
    /// Accent colour (0xRRGGBB).
    pub accent: u32,
}

pub fn info(kind: DrillKind) -> DrillInfo {
    match kind {
        DrillKind::Catch => DrillInfo {
            name: "Catch",
            tagline: "Hold on to every ball",
            what: "Balls drop one at a time, faster and faster. Bring your thumbs close together under each one to catch it.",
            why: "A caught ball is a ball you control: you choose when and where it goes next.",
            scoring: "1 point per catch. A miss resets your streak, not the run.",
            accent: 0x22d3ee,
        },
        DrillKind::Fire => DrillInfo {
            name: "Fire",
            tagline: "Hit the glowing targets",
            what: "Catch the ball, then pull your thumbs apart quickly for a power shot into a glowing target on the top edge.",
            why: "Only power shots beat a good defender, and a shot that goes where you meant it to is worth three that do not.",
            scoring: "1 to 3 points per hit, more for a harder shot. The targets start moving at 0:20.",
            accent: 0xff8a3d,
        },
        DrillKind::Snap => DrillInfo {
            name: "Snap control",
            tagline: "Hard, but not too hard",
            what: "Catch each ball and fire it as hard as you can. Spread your thumbs faster than the snap line and the band breaks.",
            why: "Finding the edge of the snap line is the difference between a weak lob and a shot nobody returns.",
            scoring: "Up to 10 points per fire, by power. A snap costs 3 points and a second of waiting.",
            accent: 0xff4d6d,
        },
        DrillKind::Split => DrillInfo {
            name: "Split",
            tagline: "Pinch, hold, split",
            what: "Pinch your thumbs and hold till the band glows white, then let the ball hit it.",
            why: "An overcharged band splits a ball in two: twice the balls in your opponents' fields, from one return.",
            scoring: "1 point per ball split, however many times it splits. The halves must leave before the next ball.",
            accent: 0xe879f9,
        },
        DrillKind::Lanes => DrillInfo {
            name: "Lanes",
            tagline: "Aim your shots",
            what: "Catch the ball and fire it out through the lit lane on the top edge. The other two lanes do not count.",
            why: "In a game the top edge has one lane per opponent: where you aim decides who gets the ball.",
            scoring: "1 point per ball fired out the lit lane. A bounce does not count, and the lit lane moves on after every ball.",
            accent: 0xa78bfa,
        },
        DrillKind::Handicap => DrillInfo {
            name: "Handicap",
            tagline: "The handicap challenge",
            what: "Return every ball. The field starts slow (×0.8), speeds up 0.1 after every 3 returns, and slows 0.1 when you miss.",
            why: "Your handicap makes the field harder or easier on your side only, so a beginner and an expert can play a fair match.",
            scoring: "No points. After 90 seconds you get the highest handicap you held for 3 returns, to save as your own.",
            accent: 0x34d399,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use twang_core::{DrillEvent, Medal};

    /// Run a drill headless for its whole minute with a bot on the band.
    fn autoplay(kind: DrillKind, seed: u64) -> AnyDrill {
        let mut d = AnyDrill::new(kind, seed, Tunables::default());
        let mut bot = demo_bot(seed);
        let dt = 1.0 / 60.0;
        let mut frames = 0;
        while !d.drill().finished() {
            let t = bot.update(d.drill().sim(), dt);
            d.drill_mut().set_touches(&t);
            d.drill_mut().step(dt);
            frames += 1;
            assert!(frames < 60 * (kind.secs() as i32 + 10), "{kind:?} did not finish in time");
        }
        d
    }

    #[test]
    fn every_drill_runs_its_time_headless_and_gives_a_result() {
        for kind in DrillKind::ALL {
            let d = autoplay(kind, 5);
            let dr = d.drill();
            assert!(dr.finished(), "{kind:?}");
            assert_eq!(dr.time_left(), 0.0);
            assert!((d.elapsed() - kind.secs()).abs() < 0.05, "{kind:?} elapsed {}", d.elapsed());
            // A result: a score and a medal consistent with the thresholds (none for the challenge).
            assert_eq!(dr.medal(), kind.medals().map_or(Medal::None, |m| m.medal(dr.score())));
            assert!(dr.best_streak() >= dr.streak());
            // It stays finished and quiet.
            let mut d = d;
            d.drill_mut().step(1.0);
            assert!(d.drill().finished());
        }
    }

    #[test]
    fn a_drill_reports_a_finished_event_once() {
        let mut d = AnyDrill::new(DrillKind::Catch, 3, Tunables::default());
        let mut finished = 0;
        for _ in 0..(61 * 60) {
            d.drill_mut().step(1.0 / 60.0);
            finished += d.drill().events().iter().filter(|e| matches!(e, DrillEvent::Finished)).count();
        }
        assert_eq!(finished, 1);
    }

    #[test]
    fn extras_are_there_for_the_right_drill_only() {
        let t = Tunables::default();
        let c = AnyDrill::new(DrillKind::Catch, 1, t.clone());
        let f = AnyDrill::new(DrillKind::Fire, 1, t.clone());
        let s = AnyDrill::new(DrillKind::Snap, 1, t.clone());
        let l = AnyDrill::new(DrillKind::Lanes, 1, t.clone());
        let h = AnyDrill::new(DrillKind::Handicap, 1, t);
        assert!(c.drop_speed().is_some() && c.targets().is_none() && c.lanes().is_none() && c.handicap().is_none());
        assert_eq!(f.targets().map(|t| t.len()), Some(3));
        let (rate, snap) = s.snap_meter().unwrap();
        assert!(rate >= 0.0 && snap > 0.0);
        let (lit, spans) = l.lanes().unwrap();
        assert!(lit < 3 && spans[0].0 == 0.0 && spans[2].1 == 1.0);
        assert_eq!(h.handicap().map(|d| d.level()), Some(8));
        for k in DrillKind::ALL {
            let i = info(k);
            assert!(!i.what.is_empty() && !i.why.is_empty());
            assert_eq!(i.name, k.name());
        }
    }
}
