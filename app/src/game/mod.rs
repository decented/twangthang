//! The in-game layer: practice matches, the field view, the scene renderer
//! and its effects.

pub mod academy;
pub mod academy_pilot;
pub mod academy_run;
pub mod celebrate;
pub mod challenge;
pub mod drill_run;
pub mod driver;
pub mod fx;
pub mod levels;
pub mod pilot;
pub mod practice;
pub mod rivals;
pub mod rocks;
pub mod scene;
pub mod solo;
pub mod view;

pub use driver::MatchDriver;
pub use practice::{PracticeKind, PracticeMatch};
pub use scene::{GameScene, Looks, Roster, RosterColour, StyledRoster};
pub use view::FieldView;

#[cfg(test)]
mod academy_tests;

#[cfg(test)]
mod challenge_tests;

#[cfg(test)]
mod climb_eval;
