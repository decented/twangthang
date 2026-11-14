//! One type for "the match this screen is showing": a practice match (host
//! and bots in-process) or an online one (host or joiner over QUIC). The
//! game and results screens only use what both have in common.

use super::practice::PracticeMatch;
use crate::online::session::{CommandKind, OnlineMatch};
use twang_core::{Slot, Vec2};
use twang_session::{ClientSession, SessionEvent};

// A practice match is built once and moved between two screens; boxing it
// buys nothing.
#[allow(clippy::large_enum_variant)]
pub enum MatchDriver {
    Practice(PracticeMatch),
    Online(Box<OnlineMatch>),
}

impl From<PracticeMatch> for MatchDriver {
    fn from(m: PracticeMatch) -> Self {
        MatchDriver::Practice(m)
    }
}

impl From<OnlineMatch> for MatchDriver {
    fn from(m: OnlineMatch) -> Self {
        MatchDriver::Online(Box::new(m))
    }
}

impl MatchDriver {
    pub fn me(&self) -> &ClientSession {
        match self {
            MatchDriver::Practice(m) => m.me(),
            MatchDriver::Online(m) => m.me(),
        }
    }

    pub fn client_command<R: Default>(&mut self, command: impl FnOnce(&mut ClientSession) -> R + 'static) -> R {
        match self {
            MatchDriver::Practice(m) => command(m.me_mut()),
            MatchDriver::Online(m) => m.client_command(command),
        }
    }

    /// [`Self::client_command`] with how it may wait in an armed room
    /// ([`OnlineMatch::client_command_as`]).
    pub fn client_command_as<R: Default>(
        &mut self,
        kind: CommandKind,
        command: impl FnOnce(&mut ClientSession) -> R + 'static,
    ) -> R {
        match self {
            MatchDriver::Practice(m) => command(m.me_mut()),
            MatchDriver::Online(m) => m.client_command_as(kind, command),
        }
    }

    pub fn now(&self) -> u64 {
        match self {
            MatchDriver::Practice(m) => m.now(),
            MatchDriver::Online(m) => m.now(),
        }
    }

    pub fn my_slot(&self) -> Slot {
        match self {
            MatchDriver::Practice(m) => m.my_slot(),
            MatchDriver::Online(m) => m.my_slot(),
        }
    }

    pub fn render_lead(&self) -> f32 {
        match self {
            MatchDriver::Practice(m) => m.render_lead(),
            MatchDriver::Online(m) => m.render_lead(),
        }
    }

    pub fn set_touches(&mut self, t: &[Vec2]) {
        match self {
            MatchDriver::Practice(m) => m.set_touches(t),
            MatchDriver::Online(m) => m.set_touches(t),
        }
    }

    pub fn advance(&mut self, dt: f32) -> Vec<SessionEvent> {
        match self {
            MatchDriver::Practice(m) => m.advance(dt),
            MatchDriver::Online(m) => m.advance(dt),
        }
    }

    pub fn autopilot(&self) -> bool {
        match self {
            MatchDriver::Practice(m) => m.autopilot(),
            MatchDriver::Online(m) => m.autopilot(),
        }
    }

    pub fn finished(&self) -> bool {
        match self {
            MatchDriver::Practice(m) => m.finished(),
            MatchDriver::Online(m) => m.finished(),
        }
    }

    pub fn online(&self) -> Option<&OnlineMatch> {
        match self {
            MatchDriver::Online(m) => Some(m),
            MatchDriver::Practice(_) => None,
        }
    }

    pub fn online_mut(&mut self) -> Option<&mut OnlineMatch> {
        match self {
            MatchDriver::Online(m) => Some(m),
            MatchDriver::Practice(_) => None,
        }
    }

    /// The online match itself (for the lobby screen).
    pub fn into_online(self) -> Option<OnlineMatch> {
        match self {
            MatchDriver::Online(m) => Some(*m),
            MatchDriver::Practice(_) => None,
        }
    }

    pub fn practice_mut(&mut self) -> Option<&mut PracticeMatch> {
        match self {
            MatchDriver::Practice(m) => Some(m),
            MatchDriver::Online(_) => None,
        }
    }

    pub fn practice(&self) -> Option<&PracticeMatch> {
        match self {
            MatchDriver::Practice(m) => Some(m),
            MatchDriver::Online(_) => None,
        }
    }

    /// Leave an online match (no-op for practice).
    pub fn leave(&mut self) {
        if let MatchDriver::Online(m) = self {
            m.leave();
        }
    }
}
