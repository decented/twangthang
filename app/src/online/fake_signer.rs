//! A stand-in My Signet for desktop testing (`--fake-signet NAME`, debug
//! builds only — this module is not compiled into release builds).
//!
//! It answers NIP-46 for one persona on `decented-signet`'s (signet-play) in-memory relay
//! network: `connect`, `get_public_key` and `sign_event` (always approved),
//! approves a `nostrconnect://` URI the way My Signet's Approve button does,
//! and publishes a kind 0 with the persona's name. The persona key is derived
//! from the name, so `--fake-signet Alex` is the same persona every run (and
//! two desktop instances with different names can play each other: the
//! attestations they exchange are ordinary signed events).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use decented_signet::relay::{Connector, FakeNetwork, Relay, RelayMsg};
use nostr::nips::nip44;
use nostr::util::JsonUtil;
use nostr::{Event, EventBuilder, Filter, Keys, Kind, PublicKey, SecretKey, Tag, Timestamp, Url};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The fake relay the fake signer and the game share.
pub const FAKE_RELAY: &str = "wss://fake-signet.invalid";

/// The persona key for a test name (stable across runs).
pub fn persona_keys(name: &str) -> Keys {
    let mut h = Sha256::new();
    h.update(b"twangthang-fake-persona-v1:");
    h.update(name.trim().to_lowercase().as_bytes());
    let sk = SecretKey::from_slice(&h.finalize()).expect("sha256 output is a valid key");
    Keys::new(sk)
}

/// The secret the fake's `bunker://` carries; its bunker refuses a first
/// `connect` without it.
const BUNKER_SECRET: &str = "fake-signet-secret";

/// The bunker key of a fake persona: not the persona's, as for a hardware
/// bunker, and stable per name.
fn bunker_keys(persona: &Keys) -> Keys {
    let mut h = Sha256::new();
    h.update(b"twangthang-fake-bunker-v1:");
    h.update(persona.secret_key().secret_bytes());
    Keys::new(SecretKey::from_slice(&h.finalize()).expect("sha256 output is a valid key"))
}

pub struct FakeSigner {
    pub persona: Keys,
    /// What the `bunker://` of a Sign in with Signet answer names.
    pub bunker: Keys,
    pub name: String,
    /// Answer Sign in with Signet without a bunker, as My Signet does for a
    /// direct-child persona.
    pub no_bunker: bool,
    relay: Arc<dyn Relay>,
    stop: Arc<AtomicBool>,
}

impl Drop for FakeSigner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn reply(persona: &Keys, client: &PublicKey, body: Value) -> Option<Event> {
    let ct = nip44::encrypt(persona.secret_key(), client, body.to_string(), nip44::Version::V2).ok()?;
    EventBuilder::new(Kind::NostrConnect, ct).tag(Tag::public_key(*client)).sign_with_keys(persona).ok()
}

impl FakeSigner {
    /// Start serving `name`'s persona on `net`.
    pub fn start(net: &FakeNetwork, name: &str) -> FakeSigner {
        let persona = persona_keys(name);
        let relay = net.connect(&[FAKE_RELAY.to_string()]);
        let profile = EventBuilder::new(Kind::Metadata, json!({ "name": name.trim() }).to_string())
            .sign_with_keys(&persona)
            .expect("sign kind 0");
        net.hub(FAKE_RELAY).publish(&profile);
        let bunker = bunker_keys(&persona);
        let s = FakeSigner { persona, bunker, name: name.trim().to_string(), no_bunker: false, relay, stop: Arc::new(AtomicBool::new(false)) };
        s.serve();
        s
    }

    fn serve(&self) {
        // The persona answers the `nostrconnect://` pairing; the bunker key
        // answers the `bunker://` of Sign in with Signet. Both sign as the persona.
        let mut sub = self.relay.subscribe(vec![Filter::new().kind(Kind::NostrConnect).pubkeys([self.persona.public_key(), self.bunker.public_key()])]);
        let (persona, bunker, relay, stop) = (self.persona.clone(), self.bunker.clone(), self.relay.clone(), self.stop.clone());
        std::thread::Builder::new()
            .name("fake-signet".into())
            .spawn(move || {
                let mut known: std::collections::HashSet<PublicKey> = Default::default();
                while !stop.load(Ordering::Relaxed) {
                    let Some(msg) = sub.try_recv() else {
                        std::thread::sleep(Duration::from_millis(3));
                        continue;
                    };
                    let RelayMsg::Event(ev) = msg else { continue };
                    // Which of the two keys was it sent to?
                    let to_bunker = ev.tags.public_keys().any(|k| *k == bunker.public_key());
                    let me = if to_bunker { &bunker } else { &persona };
                    let Ok(pt) = nip44::decrypt(me.secret_key(), &ev.pubkey, &ev.content) else { continue };
                    let Ok(req) = serde_json::from_str::<Value>(&pt) else { continue };
                    let id = req["id"].as_str().unwrap_or("").to_string();
                    let body = match req["method"].as_str().unwrap_or("") {
                        // A bunker takes a new client only with its one-shot
                        // secret; a client it knows reconnects without it.
                        "connect" if to_bunker && req["params"][1].as_str() != Some(BUNKER_SECRET) && !known.contains(&ev.pubkey) => json!({"id": id, "error": "bad secret"}),
                        "connect" => {
                            known.insert(ev.pubkey);
                            json!({"id": id, "result": "ack"})
                        }
                        "get_public_key" => json!({"id": id, "result": persona.public_key().to_hex()}),
                        "sign_event" => match sign(&persona, req["params"][0].as_str().unwrap_or("")) {
                            Some(signed) => json!({"id": id, "result": signed}),
                            None => json!({"id": id, "error": "bad event"}),
                        },
                        _ => json!({"id": id, "error": "unsupported"}),
                    };
                    if let Some(r) = reply(me, &ev.pubkey, body) {
                        relay.publish(&r);
                    }
                }
            })
            .expect("spawn fake signer");
    }

    /// What My Signet does when the person taps Approve: on a `nostrconnect://`
    /// URI it answers the pairing; on a Sign in with Signet link (`?auth=1`) it
    /// gift-wraps the signed challenge, the persona's name and a bunker to the
    /// session key.
    pub fn approve(&self, link: &str) {
        if link.starts_with("https://mysignet.app/?auth=1") {
            self.approve_auth(link);
        } else if link.starts_with("https://mysignet.app/?action=app-permission") {
            self.approve_permission(link);
        } else {
            self.approve_nostrconnect(link);
        }
    }

    /// Allow on a Play online request (`?action=app-permission`): the
    /// template signed by the persona, gift-wrapped to the session key.
    fn approve_permission(&self, link: &str) {
        let Ok(u) = Url::parse(link) else { return };
        let q = |k: &str| u.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.into_owned());
        let (Some(challenge), Some(template), Some(session)) = (q("challenge"), q("template"), q("sessionPubkey").and_then(|s| PublicKey::from_hex(&s).ok())) else { return };
        let Some(raw) = b64url_decode(&template).and_then(|b| String::from_utf8(b).ok()) else { return };
        let Some(signed) = sign(&self.persona, &raw) else { return };
        let Ok(event) = serde_json::from_str::<Value>(&signed) else { return };
        let now = Timestamp::now().as_secs();
        let body = json!({"type": "signet-app-permission-response", "permission": "online-play", "challenge": challenge, "event": event});
        let rumor = EventBuilder::new(Kind::Custom(29999), body.to_string())
            .tags([Tag::parse(["session", challenge.as_str()]), Tag::parse(["status", "approved"])].into_iter().flatten())
            .build(self.persona.public_key());
        let Ok(sealed) = nip44::encrypt(self.persona.secret_key(), &session, rumor.as_json(), nip44::Version::V2) else { return };
        let Ok(seal) = EventBuilder::new(Kind::Seal, sealed).custom_created_at(Timestamp::from(now.saturating_sub(7))).sign_with_keys(&self.persona) else { return };
        let eph = Keys::generate();
        let Ok(wrapped) = nip44::encrypt(eph.secret_key(), &session, seal.as_json(), nip44::Version::V2) else { return };
        if let Ok(wrap) = EventBuilder::new(Kind::GiftWrap, wrapped).tag(Tag::public_key(session)).custom_created_at(Timestamp::from(now.saturating_sub(3))).sign_with_keys(&eph) {
            self.relay.publish(&wrap);
        }
    }

    fn approve_auth(&self, link: &str) {
        let Ok(u) = Url::parse(link) else { return };
        let q = |k: &str| u.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.into_owned());
        let (Some(challenge), Some(origin), Some(session)) = (q("challenge"), q("origin"), q("sessionPubkey").and_then(|s| PublicKey::from_hex(&s).ok())) else { return };
        let now = Timestamp::now().as_secs();
        let Ok(auth) = EventBuilder::new(Kind::Custom(21236), "")
            .tags([Tag::parse(["challenge", challenge.as_str()]), Tag::parse(["origin", origin.as_str()])].into_iter().flatten())
            .sign_with_keys(&self.persona)
        else {
            return;
        };
        let bunker = format!("bunker://{}?relay={}&secret={BUNKER_SECRET}", self.bunker.public_key().to_hex(), FAKE_RELAY.replace(':', "%3A").replace('/', "%2F"));
        let mut body = json!({
            "type": "signet-auth-response",
            "requestId": challenge,
            "authEvent": serde_json::to_value(&auth).unwrap_or(Value::Null),
            "displayName": self.name,
        });
        if !self.no_bunker {
            body["bunkerUri"] = Value::String(bunker);
        }
        let rumor = EventBuilder::new(Kind::Custom(29999), body.to_string())
            .tags([Tag::parse(["session", challenge.as_str()]), Tag::parse(["status", "approved"])].into_iter().flatten())
            .build(self.persona.public_key());
        let Ok(sealed) = nip44::encrypt(self.persona.secret_key(), &session, rumor.as_json(), nip44::Version::V2) else { return };
        let Ok(seal) = EventBuilder::new(Kind::Seal, sealed).custom_created_at(Timestamp::from(now.saturating_sub(7))).sign_with_keys(&self.persona) else { return };
        let eph = Keys::generate();
        let Ok(wrapped) = nip44::encrypt(eph.secret_key(), &session, seal.as_json(), nip44::Version::V2) else { return };
        if let Ok(wrap) = EventBuilder::new(Kind::GiftWrap, wrapped).tag(Tag::public_key(session)).custom_created_at(Timestamp::from(now.saturating_sub(3))).sign_with_keys(&eph) {
            self.relay.publish(&wrap);
        }
    }

    fn approve_nostrconnect(&self, nostrconnect_uri: &str) {
        let Ok(u) = Url::parse(&nostrconnect_uri.replace("nostrconnect://", "https://")) else { return };
        let Some(client) = u.host_str().and_then(|h| PublicKey::from_hex(h).ok()) else { return };
        let Some(secret) = u.query_pairs().find(|(k, _)| k == "secret").map(|(_, v)| v.into_owned()) else { return };
        if let Some(r) = reply(&self.persona, &client, json!({"id": "fake-connect", "result": secret})) {
            self.relay.publish(&r);
        }
    }
}

/// Base64url without padding (the template parameter of a Play online link).
fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Sign an unsigned-event JSON template as `persona`.
fn sign(persona: &Keys, template: &str) -> Option<String> {
    let t: Value = serde_json::from_str(template).ok()?;
    let kind = t["kind"].as_u64()? as u16;
    let tags: Vec<Tag> = t["tags"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|tg| {
            let parts: Vec<String> = tg.as_array()?.iter().filter_map(|x| x.as_str().map(String::from)).collect();
            Tag::parse(parts).ok()
        })
        .collect();
    let ev = EventBuilder::new(Kind::Custom(kind), t["content"].as_str().unwrap_or(""))
        .tags(tags)
        .custom_created_at(Timestamp::from(t["created_at"].as_u64().unwrap_or(0)))
        .sign_with_keys(persona)
        .ok()?;
    serde_json::to_string(&ev).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persona_keys_are_stable_per_name() {
        assert_eq!(persona_keys("Alex").public_key(), persona_keys(" alex ").public_key());
        assert_ne!(persona_keys("Alex").public_key(), persona_keys("Sam").public_key());
    }
}
