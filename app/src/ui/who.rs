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
use twang_session::proto::clean_name;

/// Symbols that could pass for the app's own verified mark or a badge: ticks,
/// the letter V in a circle or box, shields, rosettes and medals, locks, "ID"
/// and "OK" signs, and the selectors that turn a symbol into an emoji and back.
/// No letter of any script is here. A name keeps them on the wire (it is part of
/// what a seat signs); they are only never drawn.
const MARKS: &[char] = &[
    '\u{2713}', '\u{2714}', '\u{2705}', '\u{2611}', '\u{1F5F8}', '\u{1F5F9}', '\u{221A}', '\u{237B}', '\u{10102}', '\u{1FBB1}',
    '\u{24CB}', '\u{24E5}', '\u{1F145}', '\u{1F165}', '\u{1F185}', // V
    '\u{1F6E1}', '\u{26E8}', '\u{1F530}', '\u{1F4DB}', '\u{1F3F5}', '\u{1F3C5}', '\u{1F396}', '\u{272A}', // shields, badges
    '\u{1F50F}', '\u{1F510}', '\u{1F512}', '\u{1F194}', '\u{1F197}', // locks, ID, OK
    '\u{FE0E}', '\u{FE0F}',
];

/// `text` without the symbols that could pass for a verified mark.
pub fn without_marks(text: &str) -> String {
    text.chars().filter(|c| !MARKS.contains(c)).collect()
}

/// A name someone typed, as every screen draws it. Never for a contact's
/// label, which is the viewer's own.
pub fn plain(typed: &str) -> String {
    match without_marks(typed).trim() {
        "" => clean_name(""),
        name => name.to_string(),
    }
}

/// Who sent an invite: my label for a contact, else the name they typed.
pub fn sender(invite: &decented_signet::Invite) -> String {
    let name = invite.display_sender();
    if invite.from_contact() { name } else { plain(&name) }
}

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
        Shown { name: plain(name), contact: None, key_line: None }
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
        None => Shown { name: plain(typed), contact: None, key_line: Some(key_line(persona)) },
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
    fn a_typed_name_can_not_carry_a_tick_or_a_badge() {
        for typed in ["Mum \u{2714}", "Mum\u{2714}\u{FE0F}", "\u{2705} Mum", "Mum\u{1F6E1}\u{FE0F}", "M\u{2713}um", "Mum \u{24CB}", "Mum \u{2611}\u{FE0E}"] {
            assert_eq!(plain(typed), "Mum", "{typed:?}");
            assert_eq!(Shown::plain(typed).name, "Mum");
            for seat in [Seat::Guest, Seat::Unproven, present(Keys::generate().public_key())] {
                assert_eq!(shown(typed, &seat, &[]).name, "Mum", "{typed:?} {seat:?}");
            }
        }
        for c in MARKS {
            assert!(!c.is_alphanumeric() || ('\u{2460}'..).contains(c), "{c:?} is a letter");
            assert_eq!(plain(&c.to_string()), "Player", "{c:?}: nothing left is no name");
        }
        // Letters of every script, accents, digits and other emoji stay as typed.
        for name in ["Zo\u{eb}", "\u{141}ukasz", "\u{395}\u{3bb}\u{3ad}\u{3bd}\u{3b7}", "\u{416}\u{435}\u{43d}\u{44f}", "\u{5d3}\u{5e0}\u{5d4}", "\u{641}\u{627}\u{637}\u{645}\u{629}", "\u{92a}\u{94d}\u{930}\u{93f}\u{92f}\u{93e}", "\u{e2a}\u{e21}\u{e0a}\u{e32}\u{e22}", "\u{674e}\u{5c0f}\u{9f99}", "\u{306f}\u{306a}", "\u{c9c0}\u{bbfc}", "\u{aa9c}\u{aa80}", "V", "Vee V2", "x_X-1", "Fox \u{1F98A}"] {
            assert_eq!(plain(name), name);
        }
        // My own label for a contact is never touched.
        let sam = Keys::generate().public_key();
        assert_eq!(shown("x", &present(sam), &[contact("Sam \u{2714}", sam, Tier::Kin)]).name, "Sam \u{2714}");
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
