//! Haptics: short one-shot vibrations, best effort.
//!
//! Desktop is a no-op. Android goes through `android::AndroidHaptics`: `jni` +
//! `ndk-context` calls to `Vibrator` / `VibrationEffect.createOneShot`. Any
//! error there disables haptics silently.

#[cfg(target_os = "android")]
pub mod android;

/// What happened, mapped to a duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulse {
    Catch,
    Fire,
    PowerFire,
    Snap,
    GoalConceded,
    /// A ball split on an overcharged band.
    Split,
}

impl Pulse {
    /// Vibration length in milliseconds.
    pub fn millis(self) -> u32 {
        match self {
            Pulse::Catch => 12,
            Pulse::Fire => 25,
            Pulse::PowerFire => 45,
            Pulse::Snap => 60,
            Pulse::GoalConceded => 120,
            Pulse::Split => 30,
        }
    }
}

pub trait Haptics {
    /// Fire a one-shot vibration. Never blocks, never panics.
    fn vibrate_ms(&mut self, ms: u32);
    fn set_enabled(&mut self, on: bool);
    fn enabled(&self) -> bool;

    fn pulse(&mut self, p: Pulse) {
        if self.enabled() {
            self.vibrate_ms(p.millis());
        }
    }
}

/// Desktop: does nothing (records the last pulse for tests/debug).
#[derive(Debug, Default)]
pub struct NoHaptics {
    pub on: bool,
    pub last_ms: Option<u32>,
    pub count: u32,
}

impl Haptics for NoHaptics {
    fn vibrate_ms(&mut self, ms: u32) {
        self.last_ms = Some(ms);
        self.count += 1;
    }
    fn set_enabled(&mut self, on: bool) {
        self.on = on;
    }
    fn enabled(&self) -> bool {
        self.on
    }
}

/// The platform's haptics.
pub fn platform(enabled: bool) -> Box<dyn Haptics> {
    #[cfg(target_os = "android")]
    {
        let mut h = android::AndroidHaptics::new();
        h.set_enabled(enabled);
        Box::new(h)
    }
    #[cfg(not(target_os = "android"))]
    {
        Box::new(NoHaptics { on: enabled, ..NoHaptics::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_match_spec_and_disabled_is_silent() {
        let mut h = NoHaptics { on: true, ..Default::default() };
        h.pulse(Pulse::PowerFire);
        assert_eq!(h.last_ms, Some(45));
        h.pulse(Pulse::GoalConceded);
        assert_eq!(h.last_ms, Some(120));
        h.set_enabled(false);
        h.pulse(Pulse::Catch);
        assert_eq!(h.count, 2);
        assert_eq!([Pulse::Catch, Pulse::Fire, Pulse::Snap].map(Pulse::millis), [12, 25, 60]);
    }
}
