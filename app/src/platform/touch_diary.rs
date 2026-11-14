//! The touch diary: the last couple of thousand touch events as text lines, kept
//! in memory only, so a player on a phone with no USB debugging can copy them
//! from Settings and paste them to us. Nothing is written to disk or sent.

use std::collections::VecDeque;
use std::time::Instant;

/// Lines kept; the oldest are dropped first.
pub const MAX_LINES: usize = 2000;
/// A held touch's moves are written at most this often (seconds).
const MOVE_GAP: f64 = 0.2;

#[derive(Clone, Debug)]
pub struct TouchDiary {
    created: Instant,
    /// Tests pin the clock here (seconds since creation) instead of reading it.
    pinned: Option<f64>,
    lines: VecDeque<String>,
    /// When each touch id last wrote a move line.
    last_move: Vec<(u64, f64)>,
}

impl Default for TouchDiary {
    fn default() -> Self {
        TouchDiary { created: Instant::now(), pinned: None, lines: VecDeque::new(), last_move: Vec::new() }
    }
}

impl TouchDiary {
    /// Seconds since the diary began (or the pinned test time).
    pub fn now(&self) -> f64 {
        self.pinned.unwrap_or_else(|| self.created.elapsed().as_secs_f64())
    }

    /// Stop the clock at `secs` since creation (tests).
    #[cfg(test)]
    pub fn pin_time(&mut self, secs: f64) {
        self.pinned = Some(secs);
    }

    /// Add a line, stamped with the seconds since the diary began.
    pub fn note(&mut self, text: &str) {
        if self.lines.len() >= MAX_LINES {
            self.lines.pop_front();
        }
        let line = format!("{:.3} {text}", self.now());
        self.lines.push_back(line);
    }

    /// True when touch `id` may write a move line now (and records that it did).
    pub fn move_due(&mut self, id: u64) -> bool {
        let now = self.now();
        match self.last_move.iter_mut().find(|(i, _)| *i == id) {
            Some((_, at)) if now - *at < MOVE_GAP => false,
            Some((_, at)) => {
                *at = now;
                true
            }
            None => {
                if self.last_move.len() >= 32 {
                    self.last_move.clear();
                }
                self.last_move.push((id, now));
                true
            }
        }
    }

    /// A touch is over: its next move may be written at once.
    pub fn forget_moves(&mut self, id: u64) {
        self.last_move.retain(|(i, _)| *i != id);
    }

    /// Every touch is over (a clear).
    pub fn forget_all_moves(&mut self) {
        self.last_move.clear();
    }

    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_newest_lines_each_stamped_with_seconds() {
        let mut d = TouchDiary::default();
        d.pin_time(12.3456);
        for i in 0..MAX_LINES + 5 {
            d.note(&format!("line {i}"));
        }
        assert_eq!(d.len(), MAX_LINES);
        let first = d.lines().next().unwrap();
        assert_eq!(first, "12.346 line 5", "the five oldest are gone");
        assert_eq!(d.lines().last().unwrap(), format!("12.346 line {}", MAX_LINES + 4));
    }

    #[test]
    fn a_touch_writes_a_move_at_most_every_two_tenths_of_a_second() {
        let mut d = TouchDiary::default();
        d.pin_time(1.0);
        assert!(d.move_due(3));
        d.pin_time(1.1);
        assert!(!d.move_due(3));
        assert!(d.move_due(4), "another touch has its own clock");
        d.pin_time(1.21);
        assert!(d.move_due(3));
        d.forget_moves(3);
        assert!(d.move_due(3), "a new touch with a reused id starts afresh");
    }
}
