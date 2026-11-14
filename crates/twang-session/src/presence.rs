//! Seat presence: the lobby-epoch digest, BIP-340
//! signing and verification, and the per-seat state the app shows.
//!
//! A persona attestation proves whom a runtime key *belongs to*, not that its
//! owner is in this lobby now. A seat is **present** only when its key signed
//! the digest of the current lobby epoch, and that epoch contains the viewer's
//! own fresh nonce, so the signature cannot predate the viewer's connection.

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

use secp256k1::schnorr::Signature;
#[cfg(feature = "native")]
use secp256k1::{Keypair, SecretKey};
use secp256k1::{Message, Secp256k1, VerifyOnly, XOnlyPublicKey};
use sha2::{Digest, Sha256};

use crate::proto::EpochMember;

/// Domain separator of the presence digest.
pub const DOMAIN: &[u8] = b"twang-presence-v1";
/// "checking…" lasts this long from when a seat (slot and key) first appears
/// (ms); later epochs do not renew it.
pub const CHECKING_MS: u64 = 5_000;
/// A seat is present only while the viewer's own nonce in the current epoch is
/// younger than this on the viewer's clock (ms): freshness starts from the
/// viewer's challenge, not from when the epoch arrived.
pub const EPOCH_TTL_MS: u64 = 15_000;
/// A seated client sends a new freshness nonce this often in Lobby/Results (ms).
pub const NONCE_ROLL_MS: u64 = 5_000;
/// The host counts a `Fresh` arriving sooner than this after the last as a bad message (ms).
pub const FRESH_MIN_GAP_MS: u64 = 2_000;
/// A match freeze lasts at most this long from `Start` (ms).
pub const FREEZE_MAX_MS: u64 = 600_000;
/// After `MatchOver` the freeze ends at the latest this long later (ms).
pub const POST_MATCH_FREEZE_MS: u64 = 10_000;
/// The host folds the first post-match `Fresh` of every member into one epoch
/// sent this long after the first arrives (ms).
pub const POST_MATCH_COALESCE_MS: u64 = 500;
/// A `Fresh` arriving this soon after the host leaves Lobby/Results (on
/// `Start`) is ignored silently, not counted as a bad message (ms).
pub const PHASE_EDGE_GRACE_MS: u64 = 2_000;
/// The host issues a new epoch at least this often in Lobby/Results (ms).
pub const HEARTBEAT_MS: u64 = 5_000;
/// The host issues at most one epoch per this many ms.
pub const MIN_EPOCH_GAP_MS: u64 = 500;
/// A client looks at (and signs) at most this many epochs a second.
pub const MAX_SIGNS_PER_SEC: usize = 4;

/// Signs a presence digest with the runtime key (BIP-340 Schnorr). The app
/// builds one from `decented_net::Identity::keys()` with [`signer_from_keys`].
#[cfg(feature = "native")]
pub type PresenceSigner = Box<dyn Fn(&[u8; 32]) -> [u8; 64] + Send>;

/// What the app shows for a seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeatPresenceState {
    /// The seat appeared less than [`CHECKING_MS`] ago and is not proven yet.
    /// **Show the plain `Hello` name with a small "checking" spinner, never
    /// the persona (name, avatar, contact tier, friend badge), and do not keep
    /// the previous display**: what a seat shows must not depend on any
    /// earlier state, or a host could hold a seat in `Checking` for ever to
    /// keep a verified-looking persona on screen. The app can get the persona
    /// to show from `ClientSession::verified_persona`, which is `None` here.
    Checking,
    /// Valid presence signature over the current epoch (with our own fresh
    /// nonce in it). Show the persona if its attestation also verifies.
    Present,
    /// Not proven: show the self-declared name as plain text with an
    /// "unverified" mark; never match against contacts.
    Unverified,
    /// The host says this seat is one of its bots: show the bot
    /// name and a robot badge, no "unverified" mark and no persona. A bot claim
    /// carries no identity, so a host lying about it gains nothing: the seat is
    /// never Present, never matched against contacts, never recorded.
    Bot,
}

/// Domain separator of a seat's name-and-relays digest ([`info_hash`]).
pub const INFO_DOMAIN: &[u8] = b"twang-seat-info-v1";

/// `SHA-256("twang-seat-info-v1" ‖ len(name) u16 BE ‖ name bytes ‖ relay count u8
/// ‖ for each relay: len u16 BE ‖ relay bytes)`: what a seat vouches for
/// besides its key. `name` is the seat's name as the host cleans it
/// ([`crate::proto::clean_name`]); `relays` its inbox relays as the host forwards
/// them (empty when withheld or not a valid list).
pub fn info_hash(name: &str, relays: &[String]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(INFO_DOMAIN);
    h.update((name.len() as u16).to_be_bytes());
    h.update(name.as_bytes());
    h.update([relays.len() as u8]);
    for r in relays {
        h.update((r.len() as u16).to_be_bytes());
        h.update(r.as_bytes());
    }
    h.finalize().into()
}

/// `SHA-256("twang-presence-v1" ‖ host_pubkey ‖ epoch_id (u32 BE) ‖ for each
/// member in slot order: slot ‖ pubkey ‖ nonce ‖ info)`.
pub fn digest(host_pubkey: &[u8; 32], epoch_id: u32, members: &[EpochMember]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(DOMAIN);
    h.update(host_pubkey);
    h.update(epoch_id.to_be_bytes());
    for m in members {
        h.update([m.slot]);
        h.update(m.pubkey);
        h.update(m.nonce);
        h.update(m.info);
    }
    h.finalize().into()
}

/// Domain separator of the host-key binding ([`crate::proto::ToClient::HostKey`]).
pub const HOST_KEY_DOMAIN: &[u8] = b"twang-host-key-v1";

/// `SHA-256("twang-host-key-v1" ‖ welcome ‖ runtime)`: what the host's runtime
/// key signs to bind itself to the key that signed a link's welcome (a
/// Bluetooth door key, or the runtime key itself).
pub fn host_key_digest(welcome: &[u8; 32], runtime: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(HOST_KEY_DOMAIN);
    h.update(welcome);
    h.update(runtime);
    h.finalize().into()
}

fn verify_ctx() -> &'static Secp256k1<VerifyOnly> {
    static CTX: OnceLock<Secp256k1<VerifyOnly>> = OnceLock::new();
    CTX.get_or_init(Secp256k1::verification_only)
}

/// Does `sig` verify (BIP-340) over `digest` against the x-only `pubkey`?
pub fn verify(pubkey: &[u8; 32], digest: &[u8; 32], sig: &[u8; 64]) -> bool {
    let Ok(pk) = XOnlyPublicKey::from_slice(pubkey) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(sig) else {
        return false;
    };
    verify_ctx()
        .verify_schnorr(&sig, &Message::from_digest(*digest), &pk)
        .is_ok()
}

/// A presence signer for `keys`, and the x-only public key it signs for.
#[cfg(feature = "native")]
pub fn signer_from_keys(keys: &decented_net::Keys) -> ([u8; 32], PresenceSigner) {
    let pubkey = keys.public_key().to_bytes();
    let secret = keys.secret_key().to_secret_bytes();
    let signer: PresenceSigner = Box::new(move |d: &[u8; 32]| {
        let secp = Secp256k1::signing_only();
        let Ok(sk) = SecretKey::from_slice(&secret) else {
            return [0u8; 64];
        };
        let kp = Keypair::from_secret_key(&secp, &sk);
        let mut aux = [0u8; 32];
        // A failed RNG only weakens the side-channel hardening (BIP-340 allows
        // fixed aux data); the signature stays valid.
        let _ = getrandom::fill(&mut aux);
        let sig = secp.sign_schnorr_with_aux_rand(&Message::from_digest(*d), &kp, &aux);
        *sig.as_ref()
    });
    (pubkey, signer)
}

/// 64 hex digits to 32 bytes (a `HostIdentity::pubkey`).
pub fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, pair) in b.chunks(2).enumerate() {
        out[i] = nib(pair[0])? << 4 | nib(pair[1])?;
    }
    Some(out)
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[test]
    fn digest_is_domain_separated_and_binds_every_field() {
        let m = |slot, k: u8, n: u8| EpochMember {
            slot,
            pubkey: [k; 32],
            nonce: [n; 32],
            info: [3; 32],
        };
        let base = digest(&[1; 32], 7, &[m(0, 1, 2), m(3, 4, 5)]);
        assert_ne!(
            base,
            digest(&[2; 32], 7, &[m(0, 1, 2), m(3, 4, 5)]),
            "host key"
        );
        assert_ne!(
            base,
            digest(&[1; 32], 8, &[m(0, 1, 2), m(3, 4, 5)]),
            "epoch id"
        );
        assert_ne!(
            base,
            digest(&[1; 32], 7, &[m(0, 1, 2), m(3, 4, 6)]),
            "nonce"
        );
        assert_ne!(base, digest(&[1; 32], 7, &[m(0, 1, 2), m(2, 4, 5)]), "slot");
        assert_ne!(base, digest(&[1; 32], 7, &[m(0, 1, 2)]), "membership");
        let mut other_info = [m(0, 1, 2), m(3, 4, 5)];
        other_info[1].info = [4; 32];
        assert_ne!(base, digest(&[1; 32], 7, &other_info), "name and relays");
        // Pinned layout: SHA-256(domain ‖ host ‖ id BE ‖ slot ‖ pubkey ‖ nonce ‖ info).
        let mut h = Sha256::new();
        h.update(b"twang-presence-v1");
        h.update([1u8; 32]);
        h.update([0, 0, 0, 7]);
        h.update([0u8]);
        h.update([1u8; 32]);
        h.update([2u8; 32]);
        h.update([3u8; 32]);
        let want: [u8; 32] = h.finalize().into();
        assert_eq!(want, digest(&[1; 32], 7, &[m(0, 1, 2)]));
    }

    #[test]
    fn info_hash_binds_name_and_every_relay_with_lengths() {
        let r = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let base = info_hash("Sam", &r(&["wss://a.example", "wss://b.example"]));
        assert_ne!(
            base,
            info_hash("Sam2", &r(&["wss://a.example", "wss://b.example"])),
            "name"
        );
        assert_ne!(
            base,
            info_hash("Sam", &r(&["wss://b.example", "wss://a.example"])),
            "order"
        );
        assert_ne!(base, info_hash("Sam", &r(&["wss://a.example"])), "count");
        assert_ne!(base, info_hash("Sam", &[]), "none");
        // Length prefixes: moving a byte between name and relay changes it.
        assert_ne!(
            info_hash("Sa", &r(&["mwss://a"])),
            info_hash("Sam", &r(&["wss://a"]))
        );
        // Pinned layout.
        let mut h = Sha256::new();
        h.update(b"twang-seat-info-v1");
        h.update([0u8, 3]);
        h.update(b"Sam");
        h.update([1u8]);
        h.update([0u8, 7]);
        h.update(b"wss://a");
        let want: [u8; 32] = h.finalize().into();
        assert_eq!(want, info_hash("Sam", &r(&["wss://a"])));
    }

    #[test]
    fn sign_verify_round_trip() {
        let keys = decented_net::Keys::generate();
        let (pk, sign) = signer_from_keys(&keys);
        let d = [9u8; 32];
        let sig = sign(&d);
        assert!(verify(&pk, &d, &sig));
        assert!(!verify(&pk, &[8u8; 32], &sig), "other digest");
        let other = decented_net::Keys::generate().public_key().to_bytes();
        assert!(!verify(&other, &d, &sig), "other key");
        assert!(!verify(&pk, &d, &[0u8; 64]), "garbage");
        assert!(!verify(&[0u8; 32], &d, &sig), "not a point");
    }

    #[test]
    fn hex_parses() {
        assert_eq!(parse_hex32(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(parse_hex32("ab"), None);
        assert_eq!(parse_hex32(&"zz".repeat(32)), None);
    }
}
