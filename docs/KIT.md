# The decented game kit: privacy rules and crate boundaries

Status: design. Twang Thang's main job is to prototype a kit of
libraries for decentralised games that respect privacy. Twang Thang is the
first game on it. This file says what is common to all games, and so belongs
in the kit, and the rules every kit game follows.

## The privacy rules

Every kit game keeps these. A crate that would break one is wrong, whatever the
game wants.

1. **Private play never publishes a persona-to-game link.** A persona key never signs a
   public event that names a game: no kind, `d`, `t`, `k`, `a`, `client` tag or
   label that identifies it. This includes deletions: a retraction is a kind 5
   with `e` tags only. **Explicit public result sharing** is a narrow
   exception: the player chooses a result, reviews it and explicitly posts under
   a persona whose public profile My Signet freshly confirms. A separate approved
   conditional scope for kind 1 or 30762 is mandatory; private, unknown, stale or
   unsupported profiles get no sharing control and cannot sign or publish.
   Sign-in/play permissions alone never authorise sharing. The kit does not
   decide that other participants are public: a game must not offer multiplayer
   result sharing without trustworthy current confirmation for every human
   participant. No peer flag, contact label or old relay profile substitutes for
   that confirmation. The app currently limits sharing to human-played solo Arcade.
2. **The persona-to-install link is shown only to peers.** The persona signs one
   attestation that binds this install's runtime key (kind 30420, AxeNStax's
   format). It is kept on the phone and sent only inside an encrypted channel,
   to someone already in a game or lobby with you. It is never published.
   Over Bluetooth, before you accept, a stranger in range learns only that a room is
   open: the advert's room id and a one-time door key. On the same Wi-Fi, anyone on
   the network can see an open room's name and its host's game persona, and can join
   it, with no Accept step: same network counts as being in the room. Your own game
   persona goes only to a room you chose to join: over Bluetooth once you say yes to
   joining, and on Wi-Fi as soon as you tap the room.
   **Nearby play needs no persona at all.** A player without a valid attestation
   (signed out, not yet approved, or run out) plays over Bluetooth or the same Wi-Fi as
   a **guest**: peers get the install's runtime key and the name typed on the phone,
   nothing else, and an expired attestation is not sent. One that runs out during a
   nearby game makes its player a guest there and then. A guest's seat says "not signed
   in", is never matched to a contact and never enters the played-with book. Online
   play (a room code, a link, an invite, a Keep) always needs a valid attestation. The
   host decides which door a joiner used from what its own transport proved (the LAN
   token shown from a local address, or its own Bluetooth radio), never from the
   joiner's word, and only a room hosted on a phone opts in
   (`HostConfig::nearby_guests`). A failing attestation shown at a nearby door is
   dropped, never forwarded.
3. **Proof of a seat goes end to end.** A host relays between clients, so a forwarded attestation alone proves nothing. A seat counts as present only with a runtime-key signature over a lobby epoch that includes a fresh nonce from the *viewer*, never one chosen by the prover. Attestations travel only inside the encrypted game connection. If a transport through relays is ever added, they are NIP-44-encrypted to each peer.
4. **Runtime keys are per install, per game.** Playing game A never gives out
   your inbox in game B. The key changes when you sign out. Played-with
   entries pick up the new key at the next shared game. Over Bluetooth, a host's game
   key goes out only after the host accepts you. A guest has a runtime key too: it
   proves its seat (rule 3) like any other, but says nothing about who holds it.
5. **No discovery.** Nothing asks relays "does this npub play?". You reach
   people in three ways:
   - a **room code**, live, with both of you online;
   - a **friend link**, sent over any messenger. It uses the *construction* of Signet's `contact-invite-v1` (mailbox key by HKDF from the link secret, a two-layer packet, randomised timestamps), but with runtime keys and the kit's own salt. Signet's own protocol is persona-signed through My Signet, a tap per message, and makes contacts, not play partners. It works while the other person is offline;
   - an **in-app invite** to someone in your played-with book, gift-wrapped
     (NIP-59) to their runtime key.
6. **The played-with book is local.** It holds the persona, the verified attestation, the runtime key, the name, the **inbox relays** and when you last played. It is never published or synced. Each hello carries the name and up to 3 inbox relays, so an invite can be addressed later without asking anyone.
7. **One connection per purpose.** Persona lookups (kind 0 by npub), the
   runtime-key inbox and rendezvous use separate relay connections, so no
   single connection carries both an npub and a runtime key.
   - Signed out, no My Signet connection is open at all, at launch or during solo or nearby play. One opens when the player starts a sign-in, and closes if they cancel it.
   - Persona kind-0 lookups happen one at a time, only when no name is stored, never in a batch: six lookups at once would tell a relay that those six play together.
   - Not solved: the same IP in the same minute still links them. Say so in the
     app's privacy note; don't claim more.
8. **Herd privacy across kit games.** All kit games share the same
   relay-visible kinds and tag shapes: rendezvous 20910/20911, gift wrap 1059,
   friend-link mailboxes. The game's name lives only inside hashes and
   ciphertext, so at most a relay sees "a kit app". The app id goes into the
   room-code salt, never into a visible tag.
9. **Local traffic stays local; online traffic follows the phone's route.** LAN
   sockets bind to Wi-Fi so a VPN doesn't block nearby play. Internet traffic
   (STUN, relays, peers) never bypasses the VPN.
10. **No game names in kit crates.** A `decented-*` crate takes the app id,
    name and callback as parameters. A test greps the kit crates for game
    names and fails on any hit outside test fixtures.

## What's common, and where it lives

| Concern | In the kit? | Crate |
|---|---|---|
| Relay list, order, health, backoff, fallback | yes | `decented-relays` (exists) |
| One connection per purpose (rule 7) | yes | `decented-relays`: one pool, several connection roles |
| Room codes, rendezvous, NAT punch, QUIC, LAN, VPN-safe binding | yes | `decented-net` (exists) |
| Persona sign-in (NIP-46), the local attestation, Signet contacts | yes | `decented-signet` (exists) |
| Receive the statement alongside sign-in when supported; otherwise ask the persona's signer for a game attestation via My Signet `?action=app-permission` (a persona with no bunker; a guardian approves for a child) | yes | `decented-signet` (`Signet::ask_online_permission`, `signet::permission`) |
| Peer seat proof (rule 3): build and verify | not yet | `twang-session` for now (`crates/twang-session/src/presence.rs`); it lifts into the kit with the lobby |
| Played-with book, in-app invites, inbox policy, friend links | yes | new `decented-invite` (v0.5.0); until then, in `decented-signet` behind game-neutral APIs |
| Nostr release check (kind 30063): verify, choose, download, check hash and cert | yes | nostr-release-kit (`forgesworn/nostr-release-kit`), pinned in `app/Cargo.toml`; each game supplies its own values (`app/src/release.rs`) |
| Games catalog (More games): entry = `name`, `blurb`, `package`, `channel`, `release_pubkey?`, `cert?`, `icon`. Each entry pins its own release key and cert, and an install verifies the APK's package and cert. Every kit game carries the same list minus itself (see "Games catalog" below) | yes, as app code, one list per game | `app/src/games.rs` in each game; the Android install glue is nostr-release-kit's (`dev.forgesworn.release.Updater`) |
| Lobby, host authority, match protocol, handicap, lanes | partly | `twang-session` for now. Lift the lobby and seat handshake once a second game needs them. |
| Physics, drills, bots | no | `twang-core` |

`decented-signet` no longer lives in this repository: it is in https://github.com/forgesworn/signet-play, pinned by revision (see `docs/primitives.md`).
`decented-invite` no longer lives in this repository: it is in https://github.com/forgesworn/friend-link-kit, pinned by revision (see `docs/primitives.md`).

### Games catalog

Every kit game carries the same list, minus itself. An entry is `name`, `blurb` (one short line), `package` (Android id), `channel` (the release `d` tag), `release_pubkey` (hex, optional), `cert` (SHA-256 hex of the APK signing certificate, optional) and `icon` (a bundled image). There is no remote catalog and no extra signing key: a new game appears in the next release of each game.

Trust rule: each entry pins its own release key and its own APK certificate. A release event counts for an entry only if it is signed by that entry's key and carries that entry's channel. An install checks, before Android's installer is touched, that the downloaded APK hashes and sizes as the event says, that its package equals the entry's, and that its signing certificate equals both the entry's pinned `cert` and the event's `cert`. An entry with no key or no certificate shows "Coming soon" and is never fetched.

Privacy: nothing is fetched until the More games screen opens; no persona, npub or attestation is involved or sent (the relay sees an anonymous request for public release events, as for the update check); nothing records which games the player looked at or installed.

To be listed: publish kind 30063 releases with `d=<game>-android-apk` from your own release key, then add your entry (key + cert) to each game's CATALOG, and its package to that game's manifest `<queries>`.

## Combined sign-in and online-play approval

The kit requests My Signet's version-1 `app_permission` sign-in extension.
Support depends on the installed My Signet version. The shared `decented-signet` kit
includes the app ID, installation runtime key and exact 90-day statement
window in its normal sign-in link. A supported My Signet can return the
signed statement in the same encrypted answer: one approval, without enabling
or returning a Bunker. The person can choose sign-in only.

The consumer verifies the ordinary challenge/origin/session proof first,
then the statement's signature, persona, app ID, installation key, freshness
and exact requested tags/expiry. An approved statement is stored in the
existing local attestation cache and reused across matches and app restarts.
Malformed or mismatched results are rejected. Explicit decline keeps sign-in
without online permission. An absent extension uses the existing signer or
`ask_online_permission` fallback; it is how older My Signet versions work.

New kit games need their own app ID, HTTPS origin and runtime installation
key. They must not ask for permission on each play, publish the attestation,
or inspect age or family status. Guardian decisions stay inside My Signet. Directly paired dependant phones
can use explicit full-autonomy delegation and bounded grants. NIP-46 `perms` alone
names methods/kinds; it does not describe or approve a game statement.
Kind-5 cleanup still needs explicit approval.

Wire contract, examples and verification checklist:
[My Signet app integration guide](https://github.com/forgesworn/signet-app/blob/main/docs/app-integration.md).
Retain the standalone permission flow for existing signed-in users and renewals.

## Known gaps in the current code

- On the same Wi-Fi, a room is open to anyone on the network (rule 2): the
  LAN beacon carries the room code, and the host's game persona goes to
  whoever joins, with no Accept step. That includes people who are not signed
  in: they are seated as guests, under any name they type. Gating the LAN door is an open Fray
  design question.
- A host can hide a player's attestation from the others. That player then
  shows as "not signed in" instead of verified, with no warning. Closing this
  needs a protocol change.
- The QUIC ALPN and the LAN beacon carry `twangthang` in the clear. Network
  observers and anyone on the same Wi-Fi can see it. Low risk; make both
  generic with the app id inside, at the next protocol bump.
- Game names in `decented-*` sources (about 37 hits, mostly tests and doc
  comments): `DEFAULT_APP_TAG`, `signet::APP_NAME`, `SIGNIN_CALLBACK`,
  `contacts.rs` wording. They become parameters (rule 10).
- `Signet::ask_online_permission` does not wait across launches: the ask
  (its session key and challenge) lives only in memory, for at most
  `permission_wait` (11 minutes). A guardian who answers after the app has
  closed, or after My Signet was locked, is not heard; the player asks
  again. Waiting longer needs a persisted pending ask on both phones.
- With no bunker, an approved attestation unlocks online play,
  invites (sending and the inbox) and friend links: they need the runtime
  key and a valid attestation, not a signer. Contacts (`pair_contacts`) and
  retracting old public notes still need the bunker's signer, so they stay
  off for that persona.

## Releases

- **v0.4.0, stop the leaks:**
  - rules 1, 2, 3, 5 (room codes and in-app invites), 6, 7 and 9;
  - the rule-10 test and parameterised names;
  - Settings → "Remove my old public note": the person taps it on their phone, and it signs one `e`-tag-only kind 5. It is never automatic.
- **v0.5.0, friend links:**
  - friend links on the `contact-invite-v1` wire, conformance-tested against
    its vectors;
  - `decented-invite` split out.
- **v0.7.0, play online through My Signet:**
  - a persona with no bunker asks My Signet's `?action=app-permission` (`online-play`). The guardian approves a child's on their own phone;
  - the answer must be the persona's signature over exactly the game's template. It is stored like any attestation and shown only to peers;
  - invites and friend links need a valid attestation, not a NIP-46 signer.
- **v0.7.1, More games:**
  - each kit game lists the others in a built-in catalog: one entry per game, its own release key and its signing cert pinned;
  - another game's APK is installed only if its package and cert match the pinned ones.
- **v0.8.0, Climb 2, colours and a ready lobby:**
  - protocol 12: `Hello` carries a two-colour `Style`. The host clamps it to a brightness floor and keeps everyone's colours distinct;
  - the lobby starts on a 3-2-1 when everyone is ready, and the host can hold to start;
  - the results carry who took each player's last life (`out_by`), shown as the OUT column. It is never published beyond the match's own players.
- **v0.8.1, fixes:**
  - colours are worked out again whenever someone leaves the lobby or the results;
  - a phone whose clock isn't synced yet still sees the 3-2-1;
  - network failures read plainly: no permission, no connection, or a relay's address that can't be looked up. A relay's own refusal keeps its words.
- **v0.8.2, play-online asks that don't go stale:**
  - "Open My Signet" makes a fresh ask once the old link is more than 4 minutes old (My Signet refuses links over 5 minutes old). The answer to a superseded ask is never accepted;
  - the wait reconnects once when the game comes back to the foreground, and a renewal waits for its own new answer.
- **v0.8.3, the Arcade:**
  - eight single-player high-score games, all played on one field with a closed top. Bests are kept on the phone only, and nothing goes to a relay;
  - the field can have a movable ceiling and portals. Both are local to a field and never sent over the wire.
- **v0.8.4, Arcade points by speed:**
  - a return arms the ball, and its first hit on the back wall scores 1-10 by its speed. Old Arcade bests are cleared once;
  - Fog is fully dark above its line and fades softly below it.
- **v0.8.5, the band and the Academy:**
  - a band catches only at its narrowest; wider, it bounces. A split needs a tight pinch. Each phone simulates its own field, so this needs no protocol change;
  - the Academy is 11 short lessons in split screen and slow motion. Its progress file is version 3, and a file from a newer version is never overwritten.
- **v0.8.6, fixes:**
  - the split's pinch follows the thumb offset, and the offset's Up can go below zero;
  - on Android a My Signet link opens the My Signet app when it is installed, even where Android hasn't verified the domain for it (managed phones).
- **v0.8.7, matches:**
  - a multiplayer match's player order is shuffled from the match seed; the host still routes by slot, and each phone places an arrival in the sender's lane as its own screen shows it (no protocol change; phones on 0.8.6 keep the old order and still interoperate);
  - the host can end a match once only bots are left;
  - solo matches serve the first ball to the player.
- **v0.8.8, the band:**
  - the split starts with the thumbs further apart (`overcharge_gap` 0.25 to 0.33); near a side wall the gap tightens by half of the inset the wall takes away, so a narrowest-band catch grip there is not a pinch;
  - a hard pull for a power shot snaps less (`snap_rate` 3.0 to 4.0, widen rate measured over at least 25 ms instead of 17 ms); online, the host's tunables apply to everyone;
  - the thumb offset's Up minus button goes below zero.
- **v0.8.9, saved colours:**
  - every Save in the colour picker keeps that combo (up to eight, newest first, presets not kept, local to the device); Settings shows them under SAVED: tap to wear one, long-press to forget it.
- **v0.8.10, catching and the icon:**
  - the catch threshold widens from 0.16 to 0.21 field units; the fire width stays at 0.30;
  - the app icon's band forms a broad, open curve beneath the ball.
- **v0.8.21, the shared release kit:** updates and More games use
  nostr-release-kit, the same release checks as every kit game.
- **v0.8.22, Bluetooth doors:** each Bluetooth door opening has a one-time door
  key, the host's game key goes to a joiner only after Accept, and a joiner is
  asked before anything about it is sent (rules 2 and 4).
- **Later:**
  - generic ALPN and beacon;
  - a gated LAN door;
  - lift the lobby when a second game arrives.
