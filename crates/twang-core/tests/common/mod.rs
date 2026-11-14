#![allow(dead_code)]
use twang_core::*;

pub const DT: f32 = 1.0 / 120.0;

pub fn duel_plain() -> FieldSim {
    FieldSim::new(
        FieldLayout::new(Mode::Duel, vec![1]),
        Tunables::default(),
        0,
    )
}

pub fn party_plain() -> FieldSim {
    FieldSim::new(
        FieldLayout::new(Mode::Party, vec![]),
        Tunables::default(),
        0,
    )
}

pub fn sim_with(layout: FieldLayout, t: Tunables) -> FieldSim {
    FieldSim::new(layout, t, 0)
}

/// Touch points that produce band ends at `a` and `b` (the thumbs sit `band_offset`
/// outside each end along the band line).
pub fn touches_for(a: Vec2, b: Vec2) -> [Vec2; 2] {
    twang_core::touches_for_ends(a, b, &Tunables::default())
}

/// Run `n` steps of `DT`, collecting all events.
pub fn run(sim: &mut FieldSim, n: usize) -> Vec<FieldEvent> {
    let mut all = Vec::new();
    for _ in 0..n {
        all.extend(sim.step(DT));
    }
    all
}

/// Run for `secs` seconds.
pub fn run_secs(sim: &mut FieldSim, secs: f32) -> Vec<FieldEvent> {
    run(sim, (secs / DT).round() as usize)
}

pub fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

/// Set a level slack band of `width` centred at x=0.5, y=`y`.
pub fn level_band(sim: &mut FieldSim, y: f32, width: f32) {
    sim.set_touches(&touches_for(
        Vec2::new(0.5 - width / 2.0, y),
        Vec2::new(0.5 + width / 2.0, y),
    ));
}

/// Catch a ball in a slack band: returns once the Caught event has been seen.
pub fn catch_ball(sim: &mut FieldSim, y: f32, width: f32, vy: f32) -> Vec<FieldEvent> {
    level_band(sim, y, width);
    sim.spawn_ball_at(1, Vec2::new(0.5, y + 0.3), Vec2::new(0.0, vy), None);
    let mut all = Vec::new();
    for _ in 0..600 {
        let ev = sim.step(DT);
        let caught = ev.iter().any(|e| matches!(e, FieldEvent::Caught { .. }));
        all.extend(ev);
        if caught {
            return all;
        }
    }
    panic!("ball never caught");
}

/// Widen a held band about x=0.5 from `w0` at `rate` units/s until it either
/// fires/snaps or `max_secs` pass. Returns the events.
pub fn widen_at(sim: &mut FieldSim, y: f32, w0: f32, rate: f32, max_secs: f32) -> Vec<FieldEvent> {
    let mut all = Vec::new();
    let mut w = w0;
    let n = (max_secs / DT) as usize;
    for _ in 0..n {
        w = (w + rate * DT).min(0.6);
        level_band(sim, y, w);
        let ev = sim.step(DT);
        let done = ev
            .iter()
            .any(|e| matches!(e, FieldEvent::Fired { .. } | FieldEvent::Snapped { .. }));
        all.extend(ev);
        if done {
            break;
        }
    }
    all
}
