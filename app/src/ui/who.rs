//! "The tick means your contact": how any screen names another player.
//!
//! One rule, one place. A verified tick goes **only** next to a name that is
//! the viewer's own contact label, and only for a seat that is `Present` with
//! an attestation that verifies for that contact's key. Every other name is
//! the self-typed `Hello` name, plain, without a tick (any stranger with a
//! free persona can type "Mum"). A `Present`, attested non-contact may carry
//! a small dim "verified key · npub1ab…cd" line; never a tick.
//!
//! The lobby seats, the Accept prompt, the results and the Confirm-host
//! screen all name people through [`shown`] / [`contact_of`], so there is no
//! second place a tick can come from.

use crate::online::persona::short_npub;
use crate::online::session::Seat;
use decented_signet::{Contact, Tier};
use nostr::PublicKey;

/// The contact a seat's persona is, as the viewer's own book has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatContact {
    pub id: String,
    pub name: String,
    pub tier: Option<Tier>,
}

/// What to draw for one player's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// A contact's label, else the plain typed name.
    pub name: String,
    /// `Some` only for a `Present` seat whose persona is one of my contacts:
    /// the one thing that earns the tick (and the tier badge).
    pub contact: Option<SeatContact>,
    /// "verified key · npub1ab…cd": only a `Present` non-contact.
    pub key_line: Option<String>,
}

impl Shown {
    /// The plain typed name: no tick, no tier, no key line.
    pub fn plain(name: &str) -> Shown {
        Shown { name: name.to_string(), contact: None, key_line: None }
    }

    /// Draw the verified tick beside the name.
    pub fn tick(&self) -> bool {
        self.contact.is_some()
    }
}

/// The contact a persona key belongs to.
pub fn contact_of<'a>(contacts: &'a [Contact], persona: &PublicKey) -> Option<&'a Contact> {
    contacts.iter().find(|c| c.identities.contains(persona))
}

/// "verified key · npub1ab…cd".
pub fn key_line(persona: &PublicKey) -> String {
    format!("verified key \u{b7} {}", short_npub(persona))
}

/// Name a proven persona: the contact's label with the tick, else the typed
/// name with the key line.
pub fn shown_persona(typed: &str, persona: &PublicKey, contacts: &[Contact]) -> Shown {
    match contact_of(contacts, persona) {
        Some(c) => Shown { name: c.display_name.clone(), contact: Some(SeatContact { id: c.id.clone(), name: c.display_name.clone(), tier: c.tier }), key_line: None },
        None => Shown { name: typed.to_string(), contact: None, key_line: Some(key_line(persona)) },
    }
}

/// Name a seat. Only a `Present` seat (proven in this lobby, attestation
/// verified for its key) can be a contact or carry a key line; Checking,
/// Unproven and Unverified seats are the plain typed name.
pub fn shown(typed: &str, seat: &Seat, contacts: &[Contact]) -> Shown {
    match seat {
        Seat::Present(info) => shown_persona(typed, &info.persona, contacts),
        _ => Shown::plain(typed),
    }
}

/// The tier badge beside a contact's tick.
pub fn tier_badge(t: Option<Tier>) -> &'static str {
    match t {
        Some(Tier::Kin) => "KIN",
        Some(Tier::Kith) => "KITH",
        Some(Tier::Ken) => "KEN",
        None => "FRIEND",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::Keys;

    fn contact(name: &str, persona: PublicKey, tier: Tier) -> Contact {
        Contact { id: "a".repeat(32), display_name: name.into(), identities: vec![persona], tier: Some(tier), blocked: false }
    }

    fn present(persona: PublicKey) -> Seat {
        Seat::Present(decented_signet::PersonaInfo { persona, runtime: persona, valid_from: 0, valid_until: u64::MAX })
    }

    #[test]
    fn only_a_present_contact_gets_the_tick() {
        let (sam, other) = (Keys::generate().public_key(), Keys::generate().public_key());
        let book = vec![contact("Sam", sam, Tier::Kin)];
        // The contact: label, tick, tier; the typed name is not used.
        let s = shown("sammy", &present(sam), &book);
        assert_eq!((s.name.as_str(), s.tick(), s.key_line.is_some()), ("Sam", true, false));
        // A non-contact that typed the contact's name: plain, no tick, with the key line.
        let s = shown("Sam", &present(other), &book);
        assert_eq!((s.name.as_str(), s.tick(), s.contact.is_some()), ("Sam", false, false));
        assert_eq!(s.key_line, Some(key_line(&other)));
        assert!(s.key_line.as_deref().unwrap().starts_with("verified key \u{b7} npub1"));
        // The contact's key, but not proven: nothing.
        for seat in [Seat::Checking, Seat::Unproven, Seat::Unverified("x".into())] {
            assert_eq!(shown("Sam", &seat, &book), Shown::plain("Sam"));
        }
    }
}
