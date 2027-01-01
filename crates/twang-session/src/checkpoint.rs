//! Canonical game images shared by native migration and the pure authority.
//! Encoding, domains, limits and native service requirements are unchanged.
use super::HostAuthority;
use crate::transport::{HostNetEvent, HostTransport, PeerKey};
use bincode::Options;
use fray_session::checkpoint::{state_hash, Error, Hash, Result, MAX_IMAGE};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash as KeyHash;

pub(super) const MAGIC: &[u8] = b"twang/authority-checkpoint/v1\0";
pub(crate) const SCHEMA: u32 = 4;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub config: Hash,
}
#[derive(Serialize)]
pub(super) struct Snapshot<'a> {
    pub(super) schema: u32,
    pub(super) game_protocol: u8,
    pub(super) binding: &'a Binding,
    pub(super) requires_admission: bool,
    pub(super) requires_presence: bool,
    pub(super) authority: &'a HostAuthority,
}
#[derive(Deserialize)]
pub(super) struct OwnedSnapshot {
    pub(super) schema: u32,
    pub(super) game_protocol: u8,
    pub(super) binding: Binding,
    pub(super) requires_admission: bool,
    pub(super) requires_presence: bool,
    pub(super) authority: HostAuthority,
}
pub(super) fn options() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_big_endian()
        .with_limit(MAX_IMAGE as u64)
        .reject_trailing_bytes()
}
pub(super) fn binding(host: &HostAuthority) -> Result<Binding> {
    let mut bytes = b"twang/config/v1\0".to_vec();
    // Runtime host identity and signing/admission callbacks are supplied outside
    // game configuration. A promoted host must not inherit private key material.
    bytes.extend(
        options()
            .serialize(&(
                &host.cfg.room_name,
                &host.cfg.tunables,
                host.cfg.seed,
                host.cfg.initial_balls,
                host.cfg.first_ball_to,
                host.cfg.require_persona.is_some(),
            ))
            .map_err(|_| Error::Invalid("twang config"))?,
    );
    Ok(Binding {
        config: state_hash(&bytes)?,
    })
}
pub fn checkpoint(host: &HostAuthority) -> Result<(Binding, Vec<u8>)> {
    validate(host)?;
    let binding = binding(host)?;
    let snapshot = Snapshot {
        schema: SCHEMA,
        game_protocol: crate::proto::PROTO_VERSION,
        binding: &binding,
        requires_admission: host.cfg.require_persona.is_some(),
        requires_presence: host.presence.is_some(),
        authority: host,
    };
    if options()
        .serialized_size(&snapshot)
        .map_err(|_| Error::Bounds)?
        .checked_add(MAGIC.len() as u64)
        .ok_or(Error::Bounds)?
        > MAX_IMAGE as u64
    {
        return Err(Error::Bounds);
    }
    let mut bytes = MAGIC.to_vec();
    bytes.extend(
        options()
            .serialize(&snapshot)
            .map_err(|_| Error::Invalid("twang checkpoint"))?,
    );
    Ok((binding, bytes))
}
pub(super) fn validate(host: &HostAuthority) -> Result<()> {
    fray_session::checkpoint::validate_finite(host)?;
    if host
        .security_now()
        .checked_add(crate::presence::FREEZE_MAX_MS)
        .is_none()
        || host.players.len() > super::MAX_PLAYERS
        || host.peer_slot.len() > super::MAX_PLAYERS
        || crate::sanity::tunables_ok(&host.cfg.tunables).is_err()
    {
        return Err(Error::Invalid("twang membership/config"));
    }
    for (&slot, player) in &host.players {
        if slot >= super::MAX_PLAYERS as u8
            || slot != player.slot
            || player
                .peer
                .is_some_and(|peer| host.peer_slot.get(&peer) != Some(&slot))
        {
            return Err(Error::Invalid("twang roster binding"));
        }
        // Only ever written as the default or clamped; `start` copies it into the match.
        if !(twang_core::HANDICAP_MIN..=twang_core::HANDICAP_MAX).contains(&player.handicap) {
            return Err(Error::Invalid("twang seat handicap"));
        }
    }
    for (peer, slot) in &host.peer_slot {
        if host.players.get(slot).is_none_or(|p| p.peer != Some(*peer)) {
            return Err(Error::Invalid("twang peer binding"));
        }
    }
    if let Some(m) = &host.m {
        use super::BallState;
        use twang_core::{hole_id_n, is_hole_id, split_id_n, split_id_owner};
        if m.slots.len() > super::MAX_PLAYERS
            || m.slots.iter().any(|s| *s >= super::MAX_PLAYERS as u8)
            || m.slots.windows(2).any(|w| w[0] >= w[1])
            || m.balls.len() != m.families.len()
            || m.balls.keys().any(|id| !m.families.contains_key(id))
        {
            return Err(Error::Invalid("twang ledger binding"));
        }
        let slots: std::collections::BTreeSet<_> = m.slots.iter().copied().collect();
        let eliminated: std::collections::BTreeSet<_> = m.eliminated.iter().copied().collect();
        let mut serials = std::collections::BTreeSet::new();
        for g in &m.grants {
            if !slots.contains(&g.by) || m.alive.contains(&g.by) || !m.alive.contains(&g.owner)
                || !m.last_bumper.contains_key(&g.by)
                || m.standing(g.by) > twang_core::MAX_PLACED_ROCKS || m.kept(g.by) > super::ROCKS_KEPT
                || g.serial == 0 || g.serial > host.counters.bumpers || !serials.insert(g.serial)
                || g.broken.is_some_and(|at| at > host.now) || (g.used > 0 && g.broken.is_none())
                || g.used > 31 || (g.used == 0) != g.impact.is_none()
                || g.impact.is_some_and(|(power,child)| !(1..=5).contains(&power) || (child && power >= 5)) {
                return Err(Error::Invalid("shard placement ledger"));
            }
        }
        if m.delivery > u64::from(host.counters.bumpers) * 5
            || m.delivery < m.grants.iter().map(|g| u64::from(g.used.count_ones())).sum::<u64>() {
            return Err(Error::Invalid("shard delivery cursor"));
        }
        if !m.alive.is_subset(&slots)
            || !m.connected.is_subset(&slots)
            || !eliminated.is_subset(&slots)
            || eliminated.len() != m.eliminated.len()
            || !m.alive.is_disjoint(&eliminated)
            || m.info
                .keys()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                != slots
            || m.handicaps
                .keys()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                != slots
            || m.handicaps.values().any(|h| !(twang_core::HANDICAP_MIN..=twang_core::HANDICAP_MAX).contains(h))
            || m.winner.is_some_and(|s| !slots.contains(&s))
        {
            return Err(Error::Invalid("twang match roster"));
        }
        let mut fields: BTreeMap<_, usize> = BTreeMap::new();
        let mut transit: BTreeMap<_, usize> = BTreeMap::new();
        let mut live = std::collections::BTreeSet::new();
        for (&id, state) in &m.balls {
            let owner = match *state {
                BallState::OnField(s) => {
                    *fields.entry(s).or_default() += 1;
                    Some(s)
                }
                BallState::InTransit {
                    to,
                    arrive_at,
                    deadline,
                } => {
                    if deadline < arrive_at {
                        return Err(Error::Invalid("twang transit clock"));
                    }
                    *transit.entry(to).or_default() += 1;
                    Some(to)
                }
                BallState::Dead => None,
            };
            if let Some(owner) = owner {
                if !m.alive.contains(&owner) {
                    return Err(Error::Invalid("twang live ball owner"));
                }
                live.insert(id);
                let issued = match split_id_owner(id) {
                    Some(s) => {
                        slots.contains(&s)
                            && m.split_high.get(&s).is_some_and(|&h| split_id_n(id) <= h)
                    }
                    None if is_hole_id(id) => hole_id_n(id) < m.next_hole,
                    None => id < m.next_ball,
                };
                if !issued {
                    return Err(Error::Invalid("twang unissued ball"));
                }
            }
        }
        let nonzero = |counts: &BTreeMap<_, usize>| {
            counts
                .iter()
                .filter(|(_, n)| **n != 0)
                .map(|(s, n)| (*s, *n))
                .collect::<BTreeMap<_, _>>()
        };
        if live.len() != m.live_count
            || live != m.live_ids
            || fields != nonzero(&m.field_count)
            || transit != nonzero(&m.transit_count)
        {
            return Err(Error::Invalid("twang ledger counts"));
        }
    }
    Ok(())
}

pub(crate) fn null_host() -> Box<dyn HostTransport> {
    Box::new(NullHost)
}
struct NullHost;
impl HostTransport for NullHost {
    fn poll(&mut self) -> Option<HostNetEvent> {
        None
    }
    fn send_reliable(&mut self, _: PeerKey, _: Vec<u8>) {}
    fn send_lossy(&mut self, _: PeerKey, _: Vec<u8>) {}
    fn kick(&mut self, _: PeerKey) {}
    fn set_open(&mut self, _: bool) {}
    fn set_open_keeping_token(&mut self, _: bool) {}
    fn rtt_ms(&self, _: PeerKey) -> Option<u32> {
        None
    }
    fn shutdown(&mut self) {}
}
pub(crate) mod ordered_map {
    use super::*;
    pub fn serialize<S: serde::Serializer, K: Serialize + Ord, V: Serialize>(
        map: &HashMap<K, V>,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        map.iter().collect::<BTreeMap<_, _>>().serialize(s)
    }
    pub fn deserialize<
        'de,
        D: serde::Deserializer<'de>,
        K: Deserialize<'de> + Ord + Eq + KeyHash,
        V: Deserialize<'de>,
    >(
        d: D,
    ) -> std::result::Result<HashMap<K, V>, D::Error> {
        struct Visitor<K, V>(std::marker::PhantomData<(K, V)>);
        impl<'de, K: Deserialize<'de> + Ord + Eq + KeyHash, V: Deserialize<'de>>
            serde::de::Visitor<'de> for Visitor<K, V>
        {
            type Value = HashMap<K, V>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("bounded unique map")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                if m.size_hint().is_some_and(|n| n > 1024) {
                    return Err(serde::de::Error::custom("map too large"));
                }
                let mut out = HashMap::new();
                while let Some((k, v)) = m.next_entry()? {
                    if out.len() >= 1024 || out.insert(k, v).is_some() {
                        return Err(serde::de::Error::custom("duplicate/too many keys"));
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_map(Visitor(std::marker::PhantomData))
    }
}
pub(super) mod signature_map {
    use super::*;
    struct Signature([u8; 64]);
    impl<'de> Deserialize<'de> for Signature {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Signature;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("64-byte signature")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> std::result::Result<Signature, A::Error> {
                    if seq.size_hint().is_some_and(|n| n != 64) {
                        return Err(serde::de::Error::custom("signature length"));
                    }
                    let mut bytes = [0; 64];
                    for byte in &mut bytes {
                        *byte = seq
                            .next_element()?
                            .ok_or_else(|| serde::de::Error::custom("short signature"))?;
                    }
                    if seq.next_element::<u8>()?.is_some() {
                        return Err(serde::de::Error::custom("long signature"));
                    }
                    Ok(Signature(bytes))
                }
            }
            d.deserialize_seq(Visitor)
        }
    }
    pub fn serialize<S: serde::Serializer>(
        map: &BTreeMap<twang_core::Slot, [u8; 64]>,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        map.iter()
            .map(|(k, v)| (*k, v.as_slice()))
            .collect::<BTreeMap<_, _>>()
            .serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<BTreeMap<twang_core::Slot, [u8; 64]>, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = BTreeMap<twang_core::Slot, [u8; 64]>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("eight unique 64-byte signatures")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                if map
                    .size_hint()
                    .is_some_and(|n| n > super::super::MAX_PLAYERS)
                {
                    return Err(serde::de::Error::custom("too many signatures"));
                }
                let mut out = BTreeMap::new();
                while let Some(key) = map.next_key::<twang_core::Slot>()? {
                    if out.len() == super::super::MAX_PLAYERS || out.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate/too many signatures"));
                    }
                    let sig = map.next_value::<Signature>()?;
                    out.insert(key, sig.0);
                }
                Ok(out)
            }
        }
        d.deserialize_map(Visitor)
    }
}

pub(crate) fn encode_component<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    fray_session::checkpoint::validate_finite(value)?;
    if options()
        .serialized_size(value)
        .map_err(|_| Error::Bounds)?
        > MAX_IMAGE as u64
    {
        return Err(Error::Bounds);
    }
    options()
        .serialize(value)
        .map_err(|_| Error::Invalid("checkpoint component"))
}
pub(crate) fn decode_component<T: serde::de::DeserializeOwned + Serialize>(
    bytes: &[u8],
) -> Result<T> {
    if bytes.len() > MAX_IMAGE {
        return Err(Error::Bounds);
    }
    let value: T = options()
        .deserialize(bytes)
        .map_err(|_| Error::Invalid("checkpoint component encoding"))?;
    if encode_component(&value)? != bytes {
        return Err(Error::Invalid("noncanonical checkpoint component"));
    }
    Ok(value)
}

// Refuse incompatible nested game images
// before decoding their state or constructing any retained bot clients.
pub(super) fn current_image(bytes: &[u8]) -> bool {
    bytes.strip_prefix(MAGIC).is_some_and(|body| {
        body.starts_with(&SCHEMA.to_be_bytes()) && body.get(4) == Some(&crate::proto::PROTO_VERSION)
    })
}

pub(super) fn restore_with_services(
    bytes: &[u8],
    expected: &Binding,
    transport: Box<dyn HostTransport>,
    admission: Option<super::PersonaCheck>,
    presence: Option<super::HostPresence>,
) -> Result<HostAuthority> {
    if bytes.len() > MAX_IMAGE || !current_image(bytes) {
        return Err(Error::Invalid("twang checkpoint bounds/magic"));
    }
    let mut saved: OwnedSnapshot = options()
        .deserialize(&bytes[MAGIC.len()..])
        .map_err(|_| Error::Invalid("twang checkpoint encoding"))?;
    if saved.schema != SCHEMA
        || saved.game_protocol != crate::proto::PROTO_VERSION
        || saved.binding != *expected
        || saved.requires_admission != admission.is_some()
        || saved.requires_presence != presence.is_some()
    {
        return Err(Error::Invalid("twang restore binding/services"));
    }
    saved.authority.cfg.require_persona = admission;
    saved.authority.presence = presence;
    validate(&saved.authority)?;
    if binding(&saved.authority)? != *expected || checkpoint(&saved.authority)?.1 != bytes {
        return Err(Error::Invalid("twang checkpoint roundtrip"));
    }
    saved.authority.transport = transport;
    Ok(saved.authority)
}
