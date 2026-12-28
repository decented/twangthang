//! Persona helpers: checking a peer's kind 30420 attestation, the per-seat
//! [`PersonaBook`] every client keeps for its lobby, and fitting a persona
//! name into the 12-character wire name.

use std::collections::{BTreeMap, HashMap, HashSet};

use decented_signet::attestation::AttestationError;
use decented_signet::{verify_attestation, PersonaInfo};
use nostr::{PublicKey, ToBech32};
use twang_core::Slot;
use twang_session::proto::{clean_name, MAX_NAME_CHARS};
use twang_session::SeatPersona;

/// The attestation's `d` tag. Must stay exactly this: v0.3 attestations on
/// disk and the old-note migration key off it.
pub const APP_ID: &str = "twangthang";
/// The name My Signet shows when asking for approval.
pub const APP_NAME: &str = "Twang Thang";
/// The `origin` of Sign in with Signet: signed into the challenge
/// and compared exactly. Nothing is hosted there.
pub const SIGNIN_ORIGIN: &str = "https://decented.org";
/// Where My Signet sends the player back after approving.
pub const SIGNIN_CALLBACK: &str = "twangthang://signin";
/// What My Signet shows, labelled "The app says:", when the player asks to
/// play online (`?action=app-permission`). At most 200 characters.
pub const PERMISSION_REASON: &str = "Twang Thang shows the other players in a game that it's really you.";

/// What a joiner is told when the host refuses its persona.
pub const REFUSED_TEXT: &str = "To join online you need to be signed in with My Signet, and the host couldn't confirm that you are.";
/// The same refusal on a nearby join: only a host on an older version, which
/// lets in nobody without a sign-in, says it there.
pub const NEARBY_REFUSED_TEXT: &str = "This host only lets in players signed in with My Signet. Ask them to update Twang Thang.";
/// What a signed-in joiner is told, quietly, when a nearby host seats them
/// with no attestation (the host's clock is wrong, say).
pub const UNCHECKED_TEXT: &str = "This host couldn't check your sign-in, so you're playing as a guest.";
/// What a joiner shows when the host's own persona doesn't verify.
pub const HOST_UNVERIFIED_TEXT: &str = "Couldn't confirm who the host is, so we didn't join.";
/// A verified seat is re-checked this often (attestations expire).
const RECHECK_SECS: u64 = 60;

/// What we know about a peer's persona.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerStatus {
    /// The attestation verifies for the peer's (QUIC-authenticated) runtime key.
    Verified(PersonaInfo),
    /// Missing, malformed, expired or for another key: refused at the lobby.
    Unverified(String),
}

impl PeerStatus {
    pub fn is_verified(&self) -> bool {
        matches!(self, PeerStatus::Verified(_))
    }
}

/// Check `attestation` (event JSON) against the runtime key the peer proved.
pub fn verify_peer(attestation: Option<&[u8]>, runtime: &PublicKey, now: u64) -> PeerStatus {
    match attestation {
        None => PeerStatus::Unverified("not signed in with My Signet".into()),
        Some(bytes) => match verify_attestation(APP_ID, bytes, runtime, now) {
            Ok(info) => PeerStatus::Verified(info),
            Err(e) => PeerStatus::Unverified(e.to_string()),
        },
    }
}

/// The host's admission check: the joiner's attestation must verify for the
/// key its QUIC handshake proved.
pub fn admission_check() -> twang_session::PersonaCheck {
    twang_session::PersonaCheck::new(|p| {
        let pk = PublicKey::from_slice(&p.pubkey).map_err(|e| format!("bad key: {e}"))?;
        match verify_peer(p.attestation.as_deref().map(str::as_bytes), &pk, unix_now()) {
            PeerStatus::Verified(_) => Ok(()),
            PeerStatus::Unverified(why) => Err(why),
        }
    })
}

/// Every seat's persona as **this** client checked it: the host relays each
/// seat's key and attestation, and nothing it says is taken on trust. The
/// host's own seat must also carry the key the host proved when we connected.
#[derive(Default, Debug)]
pub struct PersonaBook {
    seats: HashMap<Slot, (SeatPersona, u64, PeerStatus)>,
    /// The key and attestation that last verified in each seat. Kept while the
    /// seat is not proven, so a blip does not forget that it was valid.
    valid: HashMap<Slot, ([u8; 32], Option<Vec<u8>>)>,
    /// Seats whose attestation verified here and has run out since.
    lapsed: HashSet<Slot>,
}

impl PersonaBook {
    /// Re-check what changed (or is due): `seats` as the session holds them;
    /// `host` = the host's seat and the key it proved on connecting.
    pub fn refresh(&mut self, seats: &BTreeMap<Slot, SeatPersona>, host: Option<(Slot, [u8; 32])>, now: u64) {
        self.seats.retain(|s, _| seats.contains_key(s));
        self.lapsed.retain(|s| seats.contains_key(s));
        for (&slot, seat) in seats {
            let fresh = self.seats.get(&slot).is_some_and(|(old, at, _)| old == seat && now < at + RECHECK_SECS);
            if fresh {
                continue;
            }
            let pinned = host.filter(|(hs, _)| *hs == slot).map(|(_, k)| k);
            let status = check_seat(seat, pinned, now);
            let shown = (seat.pubkey, seat.attestation.clone());
            if status.is_verified() {
                self.valid.insert(slot, shown);
                self.lapsed.remove(&slot);
            } else if pinned.is_none_or(|k| k == seat.pubkey) && self.valid.get(&slot) == Some(&shown) && has_expired(seat, now) {
                self.lapsed.insert(slot);
            } else {
                self.lapsed.remove(&slot);
            }
            self.seats.insert(slot, (seat.clone(), now, status));
        }
    }

    /// `slot`'s attestation verified in this game and has only run out since.
    /// One that was never valid here, or that names another key, never has.
    pub fn lapsed(&self, slot: Slot) -> bool {
        self.lapsed.contains(&slot)
    }

    /// `slot`'s persona, or why it isn't shown as verified.
    pub fn status(&self, slot: Slot) -> PeerStatus {
        match self.seats.get(&slot) {
            Some((_, _, st)) => st.clone(),
            None => PeerStatus::Unverified("no persona from the host".into()),
        }
    }

    /// The verified personas, by seat.
    pub fn verified(&self) -> Vec<(Slot, PersonaInfo)> {
        let mut v: Vec<(Slot, PersonaInfo)> = self
            .seats
            .iter()
            .filter_map(|(s, (_, _, st))| match st {
                PeerStatus::Verified(i) => Some((*s, i.clone())),
                PeerStatus::Unverified(_) => None,
            })
            .collect();
        v.sort_by_key(|(s, _)| *s);
        v
    }
}

/// Nothing is wrong with the seat's attestation but its age.
fn has_expired(seat: &SeatPersona, now: u64) -> bool {
    let (Some(att), Ok(pk)) = (seat.attestation.as_deref(), PublicKey::from_slice(&seat.pubkey)) else { return false };
    verify_attestation(APP_ID, att, &pk, now) == Err(AttestationError::Expired)
}

/// One seat: the attestation must verify for the seat's key, and the host's
/// seat must be the key the host proved.
fn check_seat(seat: &SeatPersona, pinned: Option<[u8; 32]>, now: u64) -> PeerStatus {
    if pinned.is_some_and(|k| k != seat.pubkey) {
        return PeerStatus::Unverified("the host's seat names a different key than the host proved".into());
    }
    match PublicKey::from_slice(&seat.pubkey) {
        Ok(pk) => verify_peer(seat.attestation.as_deref(), &pk, now),
        Err(e) => PeerStatus::Unverified(format!("bad key: {e}")),
    }
}

/// A persona display name as a 12-character in-game name: the first word if
/// the whole name is too long and the first word fits, else trimmed with "…".
pub fn wire_name(name: &str) -> String {
    let name = name.trim();
    if name.chars().count() <= MAX_NAME_CHARS {
        return clean_name(name);
    }
    if let Some(first) = name.split_whitespace().next().filter(|w| w.chars().count() >= 2 && w.chars().count() <= MAX_NAME_CHARS) {
        return clean_name(first);
    }
    let cut: String = name.chars().take(MAX_NAME_CHARS - 1).collect();
    clean_name(&format!("{}…", cut.trim_end()))
}

/// `npub1abcd…wxyz` for a key.
pub fn short_npub(pk: &PublicKey) -> String {
    decented_signet::contacts::short_npub(pk)
}

/// The 8 characters after `npub1` (the confirm screen's key check).
pub fn npub_prefix(pk: &PublicKey) -> String {
    let n = pk.to_bech32().unwrap_or_default();
    n.strip_prefix("npub1").unwrap_or(&n).chars().take(8).collect()
}

/// Unix seconds now.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod test_keys {
    use nostr::{EventBuilder, Keys, Kind};

    /// An attestation of `runtime` signed by `persona`, as event JSON.
    pub fn attest(persona: &Keys, runtime: &nostr::PublicKey, now: u64) -> String {
        let unsigned = decented_signet::attestation::unsigned_attestation(crate::online::persona::APP_ID, &persona.public_key(), runtime, now);
        let ev = unsigned.sign_with_keys(persona).expect("sign attestation");
        serde_json::to_string(&ev).expect("json")
    }

    /// Something that is not an attestation at all (kind 1 note).
    pub fn note(keys: &Keys) -> String {
        let ev = EventBuilder::new(Kind::TextNote, "hi").sign_with_keys(keys).expect("sign");
        serde_json::to_string(&ev).expect("json")
    }
}

#[cfg(test)]
mod tests {
    use super::test_keys::*;
    use super::*;
    use nostr::Keys;

    #[test]
    fn a_real_attestation_verifies_only_for_its_runtime_key() {
        let persona = Keys::generate();
        let runtime = Keys::generate();
        let now = unix_now();
        let json = attest(&persona, &runtime.public_key(), now);
        match verify_peer(Some(json.as_bytes()), &runtime.public_key(), now) {
            PeerStatus::Verified(info) => assert_eq!(info.persona, persona.public_key()),
            other => panic!("expected verified, got {other:?}"),
        }
        let other = Keys::generate();
        assert!(!verify_peer(Some(json.as_bytes()), &other.public_key(), now).is_verified(), "bound to the runtime key");
        assert!(!verify_peer(None, &runtime.public_key(), now).is_verified());
        assert!(!verify_peer(Some(note(&persona).as_bytes()), &runtime.public_key(), now).is_verified());
        assert!(!verify_peer(Some(b"{not json"), &runtime.public_key(), now).is_verified());
    }

    #[test]
    fn the_host_admits_only_valid_unexpired_attestations_of_the_proven_key() {
        let persona = Keys::generate();
        let runtime = Keys::generate();
        let check = admission_check();
        let seat = |att: Option<String>| twang_session::PeerPersona { pubkey: runtime.public_key().to_bytes(), attestation: att, inbox_relays: Vec::new() };
        let now = unix_now();
        assert!(check.check(Some(&seat(Some(attest(&persona, &runtime.public_key(), now))))).is_ok());
        assert!(check.check(Some(&seat(None))).is_err(), "missing");
        assert!(check.check(None).is_err(), "no proven key at all");
        let expired = attest(&persona, &runtime.public_key(), now - 200 * 24 * 3600);
        assert!(check.check(Some(&seat(Some(expired)))).is_err(), "expired");
        let other = Keys::generate();
        assert!(check.check(Some(&seat(Some(attest(&persona, &other.public_key(), now))))).is_err(), "another key's");
    }

    /// What a lying host can do to a seat the session already proved present:
    /// relay another key's genuine pair, an attestation of another key, or put
    /// a stranger's persona in its own seat. The book checks each seat itself.
    #[test]
    fn the_book_checks_every_seat_and_pins_the_host_seat() {
        let now = unix_now();
        let (host_rt, host_persona) = (Keys::generate(), Keys::generate());
        let host_att = attest(&host_persona, &host_rt.public_key(), now);
        let (bob_rt, bob_persona) = (Keys::generate(), Keys::generate());
        let bob_att = attest(&bob_persona, &bob_rt.public_key(), now);
        let (alice_rt, alice_persona) = (Keys::generate(), Keys::generate());
        let alice_att = attest(&alice_persona, &alice_rt.public_key(), now);
        let seat = |k: &Keys, att: &str| SeatPersona { pubkey: k.public_key().to_bytes(), attestation: Some(att.as_bytes().to_vec()), inbox_relays: Vec::new() };
        let mut seats = BTreeMap::new();
        seats.insert(0, seat(&alice_rt, &alice_att)); // claims to be the host, carries Alice's genuine pair
        seats.insert(1, seat(&bob_rt, &alice_att)); // Bob's key, another key's attestation
        seats.insert(2, seat(&bob_rt, &bob_att)); // honest
        let mut book = PersonaBook::default();
        let pin = Some((0, host_rt.public_key().to_bytes()));
        book.refresh(&seats, pin, now);
        assert!(!book.status(0).is_verified(), "the host's seat must carry the key that signed its welcome");
        assert!(!book.status(1).is_verified(), "an attestation of another key");
        match book.status(2) {
            PeerStatus::Verified(info) => assert_eq!(info.persona, bob_persona.public_key()),
            other => panic!("Bob should verify: {other:?}"),
        }
        assert!(!book.status(3).is_verified(), "nothing for an unlisted seat");
        assert_eq!(book.verified().len(), 1);
        // The host corrects its own seat: now it verifies.
        seats.insert(0, seat(&host_rt, &host_att));
        book.refresh(&seats, pin, now);
        assert!(book.status(0).is_verified());
        // A seat that is no longer offered (not proven present) is forgotten.
        seats.remove(&2);
        book.refresh(&seats, pin, now);
        assert!(!book.status(2).is_verified());
    }

    /// An approval that runs out during the game has lapsed; one that was
    /// already out, that names another key, or that arrives later has not.
    #[test]
    fn only_an_attestation_that_was_valid_here_can_lapse() {
        let now = unix_now();
        let later = now + decented_signet::attestation::VALIDITY_SECS + 1;
        let (rt, persona) = (Keys::generate(), Keys::generate());
        let seat = |att: String| SeatPersona { pubkey: rt.public_key().to_bytes(), attestation: Some(att.into_bytes()), inbox_relays: Vec::new() };
        let att = attest(&persona, &rt.public_key(), now);
        let one = |s: &SeatPersona| BTreeMap::from([(1, s.clone())]);
        let mut book = PersonaBook::default();
        book.refresh(&one(&seat(att.clone())), None, now);
        assert!(book.status(1).is_verified() && !book.lapsed(1));
        // A seat that is unproven for a moment is still the seat that was valid.
        book.refresh(&BTreeMap::new(), None, now + 1);
        book.refresh(&one(&seat(att.clone())), None, later);
        assert!(!book.status(1).is_verified() && book.lapsed(1));
        // Another expired one in its place was never valid here.
        book.refresh(&one(&seat(attest(&Keys::generate(), &rt.public_key(), now))), None, later);
        assert!(!book.lapsed(1));
        // Out of date when it joined.
        let mut book = PersonaBook::default();
        book.refresh(&one(&seat(att)), None, later);
        assert!(!book.status(1).is_verified() && !book.lapsed(1));
        // Another key's.
        let other = seat(attest(&persona, &Keys::generate().public_key(), now));
        book.refresh(&one(&other), None, now);
        book.refresh(&one(&other), None, later);
        assert!(!book.lapsed(1));
    }

    #[test]
    fn wire_names_fit_twelve_characters() {
        assert_eq!(wire_name("Alex"), "Alex");
        assert_eq!(wire_name("Alexandra Smith"), "Alexandra");
        assert_eq!(wire_name("  Zed  "), "Zed");
        let long = wire_name("Supercalifragilistic");
        assert_eq!(long.chars().count(), 12);
        assert!(long.ends_with('…'));
        assert_eq!(wire_name(""), "Player");
        for n in ["npub1abcd…wxyz", "Ünïcødé Nåme Here"] {
            assert!(wire_name(n).chars().count() <= 12, "{n}");
        }
    }
}
