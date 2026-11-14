//! The migration setup envelope: one serialized payload
//! ([`ToClientMigration`] or [`ToHostMigration`], bincode like the rest of the
//! protocol) travels as up to [`MAX_MIGRATION_PARTS`] [`MigrationPart`]s of at
//! most [`MIGRATION_CHUNK`] bytes, and is reassembled per link. The receivers
//! only reassemble and surface the payload; the flow lives in the lobby module.

use crate::proto::{
    MigrationPart, ToClientMigration, ToHostMigration, MAX_MIGRATION_ADDR, MAX_MIGRATION_PARTS,
    MAX_MIGRATION_PAYLOAD, MAX_MIGRATION_REASON, MIGRATION_CHUNK, MIGRATION_CODE_LEN,
};
use bincode::Options;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Why a migration record was dropped. None of them closes the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reject {
    /// `parts` is 0, over [`MAX_MIGRATION_PARTS`], or differs from the record
    /// in progress.
    Parts,
    /// `part` is not the next one expected (a part 0 while a record is in
    /// progress included).
    OutOfOrder,
    /// A part over [`MIGRATION_CHUNK`] bytes, or a payload over
    /// [`MAX_MIGRATION_PAYLOAD`].
    TooLarge,
    /// The reassembled payload does not decode.
    Decode,
    /// The payload breaks a field bound: the code is not
    /// [`MIGRATION_CODE_LEN`] bytes, or an address or reason is too long.
    Bounds,
}

/// What a link's migration envelope surfaced: a complete payload, or a record
/// dropped for a protocol error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Received<T> {
    Payload(T),
    Rejected(Reject),
}

/// A migration payload: its field bounds.
pub trait Payload: Serialize + DeserializeOwned {
    /// Every `String` is within its bound.
    fn bounded(&self) -> bool;
}

impl Payload for ToClientMigration {
    fn bounded(&self) -> bool {
        match self {
            Self::Offer { code, .. } => code.len() == MIGRATION_CODE_LEN,
            Self::Standby { addr, .. } => addr.len() <= MAX_MIGRATION_ADDR,
            Self::Unprotected { reason } | Self::Withdrawn { reason } => {
                reason.len() <= MAX_MIGRATION_REASON
            }
            Self::Ask | Self::Setup { .. } | Self::Armed { .. } | Self::Switch { .. } => true,
        }
    }
}

impl Payload for ToHostMigration {
    fn bounded(&self) -> bool {
        match self {
            Self::Consent { addr, .. } => addr.len() <= MAX_MIGRATION_ADDR,
            Self::Willing | Self::Decline | Self::Ack { .. } => true,
        }
    }
}

/// Split a serialized payload into parts. `Err(TooLarge)` over
/// [`MAX_MIGRATION_PAYLOAD`]; an empty payload is one empty part.
pub fn chunk(payload: &[u8]) -> Result<Vec<MigrationPart>, Reject> {
    if payload.len() > MAX_MIGRATION_PAYLOAD {
        return Err(Reject::TooLarge);
    }
    let pieces: Vec<&[u8]> = if payload.is_empty() {
        vec![payload]
    } else {
        payload.chunks(MIGRATION_CHUNK).collect()
    };
    let parts = pieces.len() as u8;
    Ok(pieces
        .into_iter()
        .enumerate()
        .map(|(part, bytes)| MigrationPart {
            part: part as u8,
            parts,
            bytes: bytes.to_vec(),
        })
        .collect())
}

/// Serialize a payload and split it into parts. `Err(Bounds)` if a field
/// breaks its bound, `Err(TooLarge)` if it does not fit
/// [`MAX_MIGRATION_PARTS`] parts.
pub fn split<T: Payload>(msg: &T) -> Result<Vec<MigrationPart>, Reject> {
    if !msg.bounded() {
        return Err(Reject::Bounds);
    }
    chunk(&encode_payload(msg)?)
}

fn options() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_MIGRATION_PAYLOAD as u64)
}

fn encode_payload<T: Payload>(msg: &T) -> Result<Vec<u8>, Reject> {
    options().serialize(msg).map_err(|_| Reject::TooLarge)
}

/// Decode a reassembled payload: capped at [`MAX_MIGRATION_PAYLOAD`], no
/// trailing bytes, every field within its bound.
pub fn decode_payload<T: Payload>(bytes: &[u8]) -> Result<T, Reject> {
    if bytes.len() > MAX_MIGRATION_PAYLOAD {
        return Err(Reject::TooLarge);
    }
    let msg: T = options().deserialize(bytes).map_err(|_| Reject::Decode)?;
    if !msg.bounded() {
        return Err(Reject::Bounds);
    }
    Ok(msg)
}

/// One link's reassembly: one record in progress at a time (the link is a
/// reliable ordered stream). A protocol error drops the record in progress,
/// counts it, and returns the error; it never panics or closes the link.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reassembler {
    /// `parts` of the record in progress (0: none).
    parts: u8,
    /// The next `part` expected.
    next: u8,
    buf: Vec<u8>,
    rejected: u32,
}

impl Reassembler {
    /// Take one part: `Ok(Some(payload))` when it completes a record that
    /// decodes, `Ok(None)` while more parts are due.
    pub fn receive<T: Payload>(&mut self, part: MigrationPart) -> Result<Option<T>, Reject> {
        let done = self.accept(part).and_then(|bytes| match bytes {
            Some(bytes) => decode_payload(&bytes).map(Some),
            None => Ok(None),
        });
        if done.is_err() {
            self.drop_record();
            self.rejected = self.rejected.saturating_add(1);
        }
        done
    }

    /// Records dropped for a protocol error on this link.
    pub fn rejected(&self) -> u32 {
        self.rejected
    }

    /// Whether a record is in progress.
    pub fn in_progress(&self) -> bool {
        self.parts != 0
    }

    /// Forget the record in progress (a new link); the count stays.
    pub fn drop_record(&mut self) {
        self.parts = 0;
        self.next = 0;
        self.buf = Vec::new();
    }

    fn accept(&mut self, p: MigrationPart) -> Result<Option<Vec<u8>>, Reject> {
        if p.parts == 0
            || p.parts > MAX_MIGRATION_PARTS
            || (self.parts != 0 && p.parts != self.parts)
        {
            return Err(Reject::Parts);
        }
        if p.part != self.next || p.part >= p.parts {
            return Err(Reject::OutOfOrder);
        }
        if p.bytes.len() > MIGRATION_CHUNK
            || self.buf.len().saturating_add(p.bytes.len()) > MAX_MIGRATION_PAYLOAD
        {
            return Err(Reject::TooLarge);
        }
        self.parts = p.parts;
        self.next += 1;
        self.buf.extend_from_slice(&p.bytes);
        if self.next < self.parts {
            return Ok(None);
        }
        self.parts = 0;
        self.next = 0;
        Ok(Some(std::mem::take(&mut self.buf)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_to_client() -> Vec<ToClientMigration> {
        vec![
            ToClientMigration::Ask,
            ToClientMigration::Offer {
                code: "123456".into(),
                descriptor: vec![1; 300],
            },
            ToClientMigration::Setup {
                descriptor: vec![2; 300],
                initial: [3; 32],
            },
            ToClientMigration::Armed {
                armed: vec![4; 200],
                certificate: vec![5; 1004],
            },
            ToClientMigration::Standby {
                addr: "a".repeat(MAX_MIGRATION_ADDR),
                token: [6; 32],
            },
            ToClientMigration::Switch { token: [7; 32] },
            ToClientMigration::Unprotected {
                reason: "r".repeat(MAX_MIGRATION_REASON),
            },
            ToClientMigration::Withdrawn {
                reason: String::new(),
            },
        ]
    }

    fn every_to_host() -> Vec<ToHostMigration> {
        vec![
            ToHostMigration::Willing,
            ToHostMigration::Consent {
                descriptor: vec![7; 300],
                addr: "192.168.1.20:40000".into(),
                token: [8; 32],
            },
            ToHostMigration::Decline,
            ToHostMigration::Ack { ack: vec![9; 200] },
        ]
    }

    fn reassemble<T: Payload>(parts: Vec<MigrationPart>) -> T {
        let mut r = Reassembler::default();
        let n = parts.len();
        for (i, p) in parts.into_iter().enumerate() {
            let got = r.receive::<T>(p).unwrap();
            if i + 1 < n {
                assert!(got.is_none());
            } else {
                return got.unwrap();
            }
        }
        unreachable!("no parts")
    }

    #[test]
    fn every_payload_round_trips_through_split_and_reassembly() {
        for m in every_to_client() {
            assert_eq!(reassemble::<ToClientMigration>(split(&m).unwrap()), m);
        }
        for m in every_to_host() {
            assert_eq!(reassemble::<ToHostMigration>(split(&m).unwrap()), m);
        }
    }

    #[test]
    fn an_eight_human_cert0_inside_armed_chunks_and_reassembles() {
        let armed = ToClientMigration::Armed {
            armed: (0..400).map(|i| i as u8).collect(),
            certificate: (0..1004).map(|i| (i * 7) as u8).collect(),
        };
        let parts = split(&armed).unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts
            .iter()
            .all(|p| p.parts == 2 && p.bytes.len() <= MIGRATION_CHUNK));
        assert_eq!(parts[0].bytes.len(), MIGRATION_CHUNK);
        assert_eq!(reassemble::<ToClientMigration>(parts), armed);
    }

    #[test]
    fn a_switch_carrying_the_lan_token_fits_one_part() {
        let m = ToClientMigration::Switch { token: [0xFF; 32] };
        let parts = split(&m).unwrap();
        assert_eq!(parts.len(), 1);
        assert!(parts[0].bytes.len() <= MIGRATION_CHUNK);
        assert_eq!(reassemble::<ToClientMigration>(parts), m);
    }

    #[test]
    fn the_chunker_refuses_over_four_parts_and_out_of_bound_fields() {
        assert_eq!(chunk(&vec![0; MAX_MIGRATION_PAYLOAD]).unwrap().len(), 4);
        assert_eq!(
            chunk(&vec![0; MAX_MIGRATION_PAYLOAD + 1]),
            Err(Reject::TooLarge)
        );
        assert_eq!(
            chunk(&[]).unwrap(),
            vec![MigrationPart {
                part: 0,
                parts: 1,
                bytes: vec![]
            }]
        );
        let big = ToHostMigration::Ack {
            ack: vec![0; MAX_MIGRATION_PAYLOAD],
        };
        assert_eq!(split(&big), Err(Reject::TooLarge));
        for code in ["12345", "1234567"] {
            let offer = ToClientMigration::Offer {
                code: code.into(),
                descriptor: vec![],
            };
            assert_eq!(split(&offer), Err(Reject::Bounds));
        }
        let addr = ToClientMigration::Standby {
            addr: "a".repeat(MAX_MIGRATION_ADDR + 1),
            token: [0; 32],
        };
        assert_eq!(split(&addr), Err(Reject::Bounds));
        let reason = ToClientMigration::Withdrawn {
            reason: "r".repeat(MAX_MIGRATION_REASON + 1),
        };
        assert_eq!(split(&reason), Err(Reject::Bounds));
        let consent = ToHostMigration::Consent {
            descriptor: vec![],
            addr: "a".repeat(MAX_MIGRATION_ADDR + 1),
            token: [0; 32],
        };
        assert_eq!(split(&consent), Err(Reject::Bounds));
    }

    fn two_parts() -> Vec<MigrationPart> {
        let parts = split(&ToClientMigration::Setup {
            descriptor: vec![1; 1200],
            initial: [2; 32],
        })
        .unwrap();
        assert_eq!(parts.len(), 2);
        parts
    }

    /// After a rejection the record is gone and a fresh one still reassembles.
    fn recovers(r: &mut Reassembler) {
        assert!(!r.in_progress());
        let m = ToClientMigration::Switch { token: [9; 32] };
        let parts = split(&m).unwrap();
        assert_eq!(
            r.receive::<ToClientMigration>(parts[0].clone()),
            Ok(Some(m))
        );
    }

    #[test]
    fn a_part_with_a_different_parts_count_drops_the_record() {
        let parts = two_parts();
        let mut r = Reassembler::default();
        assert_eq!(r.receive::<ToClientMigration>(parts[0].clone()), Ok(None));
        let mut wrong = parts[1].clone();
        wrong.parts = 3;
        assert_eq!(r.receive::<ToClientMigration>(wrong), Err(Reject::Parts));
        assert_eq!(r.rejected(), 1);
        recovers(&mut r);
        for parts in [0, MAX_MIGRATION_PARTS + 1] {
            let p = MigrationPart {
                part: 0,
                parts,
                bytes: vec![],
            };
            assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::Parts));
        }
        assert_eq!(r.rejected(), 3);
    }

    #[test]
    fn an_out_of_order_part_drops_the_record() {
        let parts = two_parts();
        // Part 1 first.
        let mut r = Reassembler::default();
        assert_eq!(
            r.receive::<ToClientMigration>(parts[1].clone()),
            Err(Reject::OutOfOrder)
        );
        assert_eq!(r.rejected(), 1);
        recovers(&mut r);
        // Part 0 twice: the record in progress is dropped, so its real part 1 fails too.
        let mut r = Reassembler::default();
        assert_eq!(r.receive::<ToClientMigration>(parts[0].clone()), Ok(None));
        assert_eq!(
            r.receive::<ToClientMigration>(parts[0].clone()),
            Err(Reject::OutOfOrder)
        );
        assert_eq!(
            r.receive::<ToClientMigration>(parts[1].clone()),
            Err(Reject::OutOfOrder)
        );
        assert_eq!(r.rejected(), 2);
        recovers(&mut r);
        // A part index at or past `parts`.
        let mut r = Reassembler::default();
        let p = MigrationPart {
            part: 2,
            parts: 2,
            bytes: vec![],
        };
        assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::OutOfOrder));
        recovers(&mut r);
    }

    #[test]
    fn an_oversized_part_drops_the_record() {
        let mut r = Reassembler::default();
        let p = MigrationPart {
            part: 0,
            parts: 2,
            bytes: vec![0; MIGRATION_CHUNK],
        };
        assert_eq!(r.receive::<ToClientMigration>(p), Ok(None));
        let p = MigrationPart {
            part: 1,
            parts: 2,
            bytes: vec![0; MIGRATION_CHUNK + 1],
        };
        assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::TooLarge));
        assert_eq!(r.rejected(), 1);
        recovers(&mut r);
    }

    #[test]
    fn a_payload_that_does_not_decode_or_breaks_a_bound_is_dropped() {
        let mut r = Reassembler::default();
        // An unknown variant index.
        let p = MigrationPart {
            part: 0,
            parts: 1,
            bytes: 99u32.to_le_bytes().to_vec(),
        };
        assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::Decode));
        // Trailing bytes after a valid payload.
        let mut bytes = encode_payload(&ToClientMigration::Switch { token: [1; 32] }).unwrap();
        bytes.push(0);
        let p = MigrationPart {
            part: 0,
            parts: 1,
            bytes,
        };
        assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::Decode));
        // A Vec length past the cap: refused, not allocated.
        let mut bytes = 3u32.to_le_bytes().to_vec(); // Armed
        bytes.extend(u64::MAX.to_le_bytes());
        let p = MigrationPart {
            part: 0,
            parts: 1,
            bytes,
        };
        assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::Decode));
        // A 7-byte code and an overlong reason, as a sender that skipped the check would build them.
        let bad = [
            ToClientMigration::Offer {
                code: "1234567".into(),
                descriptor: vec![],
            },
            ToClientMigration::Unprotected {
                reason: "r".repeat(MAX_MIGRATION_REASON + 1),
            },
        ];
        for m in bad {
            let p = chunk(&encode_payload(&m).unwrap()).unwrap().remove(0);
            assert_eq!(r.receive::<ToClientMigration>(p), Err(Reject::Bounds));
        }
        let m = ToHostMigration::Consent {
            descriptor: vec![],
            addr: "a".repeat(MAX_MIGRATION_ADDR + 1),
            token: [0; 32],
        };
        let p = chunk(&encode_payload(&m).unwrap()).unwrap().remove(0);
        assert_eq!(r.receive::<ToHostMigration>(p), Err(Reject::Bounds));
        assert_eq!(r.rejected(), 6);
        recovers(&mut r);
    }

    #[test]
    fn garbage_parts_never_panic() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut client = Reassembler::default();
        let mut host = Reassembler::default();
        for _ in 0..5_000 {
            let len = (next() % (MIGRATION_CHUNK as u64 + 50)) as usize;
            let p = MigrationPart {
                part: (next() % 6) as u8,
                parts: (next() % 6) as u8,
                bytes: (0..len).map(|_| next() as u8).collect(),
            };
            let _ = client.receive::<ToClientMigration>(p.clone());
            let _ = host.receive::<ToHostMigration>(p);
            assert!(
                client.buf.len() <= MAX_MIGRATION_PAYLOAD
                    && host.buf.len() <= MAX_MIGRATION_PAYLOAD
            );
        }
        for len in 0..64 {
            let bytes: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let _ = decode_payload::<ToClientMigration>(&bytes);
            let _ = decode_payload::<ToHostMigration>(&bytes);
        }
    }
}
