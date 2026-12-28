# Host migration

The app can host an armed room, act as its standby or play in it as a client,
and survive a takeover ("App wiring" below). The migration screens (the backup
choice, the consent prompt and the migration states) are in the lobby, behind a
"Protect this room" button that is off by default and is switched on from the developer
panel. The implementation adds Fray's fixed original/standby commit fence and
complete Twang authority/bot checkpoints, the arming handshake over the room's
links and the switch from an armed room to protected play. The subprocess kill
trial (last section) covers the two-player phone-host case. There is one
automatic takeover; loss of the designated standby pauses an armed room.

## Native lobby bootstrap

`twang_session::migration::LobbyOffer::prepare` captures a frozen, drained native
lobby with the real admitted runtime keys. It binds the current room code,
configuration, built-in content and stable seat routes. Human members require
the existing admission verifier; bots retain their complete client/controller
state without acquiring human identities. The creator retains control rights.

The caller must freeze ordinary authority/client updates and drain local
traffic before capture. Bot arming rejects a non-quiescent local hub. An error
after arming leaves the caller responsible for keeping the room paused or for
undoing the arming; `HostArming` (below) does both. The current builder supports a QUIC room
with the usual mux and at most one local human. Bluetooth migration is outside
the first profile.

Only the public descriptor and initial image hash are exposed before consent.
The explicitly selected standby calls `consent_lobby_offer` after consent in its
own application. That helper checks the actual local and host connection keys,
room, content, schema and signatures. Consent grants full hidden gameplay state
access. Joining the room alone does not grant it. `LobbyOffer::accept` rechecks
the selected admitted connection and the unchanged complete native checkpoint.

`ConsentedLobby::into_activation` consumes the admitted original-to-standby
connection. The resulting `LobbyActivation` owns the private image transfer.
`LobbyStandby` owns its receiving listener and performs fresh native restore
before making an Armed certificate available. Every fresh restore attempt uses
the owned admission policy; the local services factory recreates an inactive
presence signer for the standby's runtime key. Neither callbacks nor private
keys enter a checkpoint.

Both halves check actual UTC admission and live authenticated keys throughout
transfer, native validation and readiness publication. Expiry or loss latches a
failure. Restore retries retain the original five-second deadline. Handoffs
carry the same transport, framing counters and receive queue; early receiving
transport events remain bounded and ordered for the later runtime.

The wrappers do not implement normal gameplay routing, automatic failure
detection, recovery or discovery. The arming coordinators below own the frozen
boundary and drive these wrappers over the room's own links; the app drives
the coordinators ("App wiring"), and its screens expose
the backup control.

## Arming over the room's links

`migration::HostArming` (host) and `migration::ClientArming` (every joined
client) run the handshake as real `ToClient::Migration` / `ToHost::Migration`
messages, from the host's choice of standby to an armed room. Both are
poll-driven and report an `ArmingState`: `Idle`, `Asking`, `AwaitingConsent`,
`Activating`, `Armed`, `Switching` (a client whose `Switch` verified),
`Unprotected { reason }` or `Refused { reason }`.

- **Phase 1 (lobby running).** `HostArming::start(host, bots, network, cfg,
  identity, selected)` refuses with a visible reason, sending nothing, when the
  room is not a lobby, is already armed or arming, runs a ready 3-2-1, has no
  persona check, was opened with an online code, has a Bluetooth player or
  Bluetooth joiner, has a remote player who did not join over the LAN, has
  anyone (the host included) who is not signed in, or
  `selected` is not a seated remote player. Otherwise it sends `Ask`. The
  device shows its consent screen (`consent_requested`, then `answer`) and
  sends `Willing` or `Decline`; the host reads it through
  `HostAuthority::take_migration` (the ordinary update path).
- **Attempt identity is bound by ordering** (the payloads carry no attempt id):
  `start` discards everything the authority queued before its `Ask`, and a new
  `Ask` on a client discards a yes given to an earlier one. Phase 1 gives up
  after 60 s on both sides.
- **Phase 2 (frozen).** After `Willing`, the host waits for a frame in which
  the lobby is settled: no lobby change waiting to go out, nobody on the join
  confirm screen, and both directions of the loopback hub (bots and the host's
  own player) drained, which bot arming requires. In that frame it freezes the
  authority, runs `LobbyOffer::prepare` and sends `Offer` to the selected
  device, which re-checks LAN (its own join path), not Bluetooth and the same
  room code, then consents automatically (`consent_lobby_offer`,
  `host_standby`) and sends the signed `Consent` with its pair listener. The
  host `accept`s, dials the pair link session-bound, and only once it is
  admitted creates the activation source (consent precedes activation). It
  then sends `Setup` to every remote human; each verifies the descriptor
  (`Descriptor::verify`, the room, host, game, schema and content, and for the
  standby its own consent) and signs its `CapabilityAck` once, keeping the
  exact bytes (`capability_ack`). A playing host signs its own seat. The host
  acknowledges each ACK within Fray's 5 s window; an ACK at or after 5 s is
  reported as a timeout naming the client, a bad one as invalid naming it.
- **The freeze.** `HostAuthority::update` returns at once while
  `migration_frozen()`, before it stamps the clock, so the prepared image
  (authority and bots, `checkpoint_batch`) stays byte-identical until `Armed`
  (checked again in `finish`). The coordinator reads the room's `QuicHost`
  directly: seated players' migration parts come to it; every other event is
  held, in order, and handed back at the thaw, where the next `update` reads
  it before anything newer and stamps it with that frame's time. Loopback
  traffic (the host's own player) stays queued in the hub and is read at the
  thaw too; bot arming leaves the hub out of the armed image, so it does not
  move the image. Every lobby control is refused while frozen: `start`
  (`Err(HELD_FOR_ARMING)`), `to_lobby`, `kick`, `kick_pending`,
  `accept_pending`, `end_early` (all `false`), `set_tunables` (`Err`),
  `set_presence_signer` and `drop_waiting_bluetooth` (no effect), and the
  crew's `add_bot`, `remove_bot` and `set_difficulty` (refused while armed).
- **Frame contract.** Poll `HostArming` after the frame's native updates:
  `host.update`, `bots.update` and the host's own player. The app may call
  both every frame: from `prepare` the bots are armed, and `BotCrew::update`
  is a no-op while armed (as `host.update` is while frozen), including after
  `Armed` and the thaw; armed bots move only through certified migration
  steps. Poll `ClientArming` with the events that frame's
  `ClientSession::update` returned.
- **Bounds.** Per peer, held events plus migration parts are capped at 64
  records and 32 KiB; a peer over it is disconnected (no ban), its held events
  dropped but its `Left` kept. A `Left` is always held, outside every bound.
  The whole boundary is capped at Fray's journal bounds; overflow fails arming
  (unprotected) instead of dropping events.
- **Failures.** Any failure undoes what `prepare` changed (the security clock
  and its anchor, the controller and authority keys, and the bots' arming),
  releases the boundary and tells the clients: once `Setup` went out every
  remote human gets `Unprotected` (or `Withdrawn`) and resets, so a later
  attempt starts clean; before that only the selected device is told. `finish`
  marks the attempt done only after its fallible steps. A roster player leaving
  ends the attempt, and so does a player joining during phase 2: the held
  `Joined` is checked on every phase-2 poll, so arming ends with "A player
  joined while arming." (refused before `Setup`, unprotected after) before
  `Setup` discloses more, with `finish` checking again as a backstop; the
  newcomer is seated natively at the thaw (the room is never closed, so the LAN token the switch
  re-dial needs is kept).
- **Ready and silence rules.** Arming is refused while a ready 3-2-1 runs: a
  freeze would stall it into the stall branch ("counting down again"). The
  silence rule (`READY_SILENCE_MS`) does not fire on frozen time: held
  `StillReady`s and the own player's queued traffic are read at the thaw
  before `eval_ready`, stamped with the thaw time. Clients may see seats as
  unverified for the length of phase 2 (no epoch goes out while frozen); the
  first post-thaw frame sends the next epoch, as the security clock moves
  again once `prepare` is undone.
- **`cancel`** before the end undoes, releases and withdraws. After `Armed` it
  does nothing: the frozen, armed room belongs to the caller (`take_armed`,
  then `HostSwitch::start`, below). `ArmedHost` now carries what `prepare`
  changed, so a switch that fails before its pin can still undo it.

The app's separate Bluetooth room is not read by the coordinator, so
a Bluetooth joiner arriving during phase 2 is not a held `Joined`: the app
keeps its Bluetooth door shut while arming and while armed ("App wiring"). If one gets through anyway,
it shows up pending after the thaw and is never seated: `accept_pending`
returns `false` whenever the room is armed (anchored migration clock) or
frozen, not only while frozen, and any other pending seat (a LAN `Hello`) is
refused as `InProgress`, since its seat would not be in the armed roster.

## The armed bundle and the switch

`migration::HostSwitch` (host) and `migration::ClientSwitch` (every client,
from `ClientArming::take_switch`) take an armed room to protected play over the
room's own messages (`twang-session/src/migration/switch.rs`). Both report a
`SwitchState`: `Switching`, `Protected { unprotected }` or
`Unprotected { reason }`. The design mirrors Stampede's reviewed switch, with
these Twang differences: there is no `PlayerHost` (the switch holds the
`HostPlayerRoute`s and the app drives them after `take_room`), the listener is
pinned in place (`QuicHost::pin_player_routes`), the app keeps owning every
`ClientSession` (passed to `ClientSwitch::poll`), and a failure before the pin
also undoes arming.

- **One standby listener.** The standby's control listener is the pair
  listener: `host_standby`'s `QuicHost` goes from `ClientStage::Listening`
  through `LobbyStandby` and `StandbyBootstrap::network` into `LiveStandby`,
  whose `control_listener()` reads that handle and whose `frame_warm` frames
  the roster's `ControlPlayer` joins on it. `ArmedHost` keeps the address and
  token from the signed `Consent` (`standby`, `standby_token`), and the switch
  forwards them unchanged.
- **Host.** `HostSwitch::start(host, bots, network, armed, identity, clock)`
  builds the original's `LivePrimary` from a restored copy of the frozen lobby
  (`checkpoint_runner`, then `restore_runner` with no transport, the lobby's
  persona check and presence signed by `identity`): the armed initial image.
  The lobby authority and its bots stay frozen and armed, so a failure before
  the pin can give them back. cert0 (the standby's index-0 certificate) is
  already in the finished `Primary` at `Armed` (`LivePrimary::armed_membership`),
  so the first `poll` sends every remote roster human `Armed { armed,
  certificate }`, `Standby { addr, token }` and `Switch { token }`, in that
  order on its ordered link. `Switch` carries the ordinary listener's LAN
  token at that moment, which may differ from the one the clients joined
  with: every open or close of the room rotates it (Fray's `set_open`). In
  Twang the room closes when the eighth human sits down
  (`HostAuthority::set_open(false)` at `MAX_PLAYERS`), when a match starts,
  and reopens on the way back to the lobby or when a seat frees up in the
  lobby. The Bluetooth door is a separate virtual host (`HostLink::set_open`
  opens and closes it with the LAN handle, but its token is its own), and
  arming refuses a room with Bluetooth players. Each payload is checked to
  fit (`wire::split`) before anything is sent. Every `poll` probes and reads the pair link, as the armed room's
  driver does, so the standby's watch never sees a silent original while the
  room switches.
- **Leaves, stragglers, pin.** The host reads the room's listener itself. It
  waits up to 5 s (`SWITCH_LEAVE_MS`) for the roster's ordinary links to
  leave. A straggler is sent `Unprotected { reason }` while its link exists,
  then closed. Any other peer that joins between `Armed` and the pin is closed
  as it arrives and never seated. Then `pin_player_routes` pins the listener in
  place with the frontier certificate, retried: Fray refuses while an ordinary
  link is still seated (reported as `Unauthorized`), and pinning again with the
  same descriptor is accepted. A handshake still pending on the unpinned
  listener does not hold the pin off: Fray's pin closes it as a closed room.
  The room is not closed before the pin, so the token `Switch` carried still
  admits the re-dials.
- **Routes and the missed-switch report (C7).** After the pin the switch reads
  the pinned listener for up to 5 s (`SWITCH_ROUTE_MS`), or until every
  non-straggler is attached: each pinned connection attaches its
  `HostPlayerRoute` (a refused one is closed), an attached route takes its
  frames (a client whose standby link finished early already plays) and a
  dropped link parks its route. It then reports `Protected { unprotected }`,
  which lists every roster human with no attached route: a straggler ("did
  not switch to the armed room within 5 s"), or a client that left but never
  reconnected. `take_room` hands over the `LivePrimary` and the routes; the
  app keeps the `QuicHost`, now the armed room's pinned player listener.
- **A late re-dial.** A client re-dials for up to 10 s after `Switch`
  (`SWITCH_JOIN_MS`), but the host's route window ends 5 s after the pin, so
  its pinned connection can arrive after `take_room` (the host listed it as
  "did not reconnect"). The app must attach it with
  `LivePrimary::attach_route(network, peer, admission)`: the switch's own
  attach path, which attaches the route and cancels the park the pin gave it.
  `HostPlayerRoute::attach` alone leaves the player parked, and it would
  depart 30 s after the pin while it plays.
- **Parked at the pin.** When the pin succeeds every remote roster human is
  parked (`LivePrimary::park`, stamped on the runner clock at pin time).
  Attaching its route with `LivePrimary::attach_route` cancels the park
  (Fray grants each player one initial route only, so a dropped term-0 link
  can never attach again and is still never unparked). One that never
  attaches is departed by the existing 30 s rule (`PARKED_DEPARTURE_MS`) in
  one batch, its watermark retired. The room never pauses for it.
- **The host's own seat.** A playing phone host's own player is not a roster
  human: it gets no bundle and is never listed or parked. Once the switch is
  `Protected`, and before `take_room` (so before the first armed commit),
  `HostSwitch::attach_own(client)` attaches it in process (`HostSelfRoute`,
  with the ACK the host signed at arming, the armed initial record and the
  original's keys). At a takeover it dies with the device and its player
  departs.
- **Client.** `ClientArming` keeps `Armed` and `Standby` (only after it
  acknowledged a setup). On `Switch` it verifies the bundle before it closes
  anything: the descriptor it verified; its exact ACK and that ACK's initial
  hash; `Armed` decoded under the root's context and `verify_initial` against
  that hash; cert0 verified, at the same receipt, listing the armed roster
  exactly and this device's player and key; and a private-network standby
  address. Only then does it close the ordinary link and report
  `ArmingState::Switching`. A refused bundle leaves the link open and the
  device `Unprotected`; the host then closes it as a straggler and lists it.
  The standby device verifies `Switch` only once its own bootstrap is ready
  (its Armed reply may still be flushing when `Switch` arrives); its app
  takes the bootstrap (`take_standby`) once the state is `Switching`, starts
  its `LiveStandby` and passes it to `take_switch`. If that bootstrap fails
  instead, the pending `Switch` is dropped with the bundle: the device never
  switches, keeps its ordinary link and is `Unprotected` (the host, which
  lost the same pair link, thaws the lobby with the device still seated). A
  standby device that starts its switch without its running `LiveStandby`
  falls back to an ordinary rejoin, as a failed re-dial does (below).
- **Re-dial.** `take_switch(standby)` starts `ClientSwitch`. It re-dials the
  original's LAN address from this device's own join
  (`ClientArming::rejoin(addr, token)`), never an address from the bundle,
  with the token from `Switch` (received over the admitted host link) and the
  session-bound player role (`net::join_player_route`). `PinnedJoin::until`
  retries while the pin races: a handshake-stage `Network` (an unpinned
  listener refuses a session-bound join with `BAD_HELLO`) and `RoomClosed`
  (the pin closing a handshake it preempts) as well as connecting failures.
  It is bounded by one deadline, with the backoff capped at 400 ms; identity,
  admission and version refusals stay final. `QuicClient::failed_join`
  exposes the failed stage and reason.
- **The client's budget.** A client cannot see the pin, so its whole switch
  (the re-dial and the standby link) is bounded by `SWITCH_JOIN_MS`, 10 s
  from `Switch`: the host's leave window plus its route window. Each
  connection attempt has its own 2 s deadline inside that budget.
- **Route and standby link.** The route is `ClientPlayerRoute::new` with the
  exact ACK the device signed and cert0. The standby device builds it on its
  running `LiveStandby`'s sender (with the same armed record) and is
  protected by its role, without dialling a standby link. Every other client
  then prepares its `ControlPlayer` link (`net::join_standby_route`,
  `prepare_standby`). Any failed step reports `Unprotected { reason }`;
  `take_route` returns the route if one was built. While it switches the app
  does not run the session's own `update` (its link is closed and its game
  time is held at the freeze).
- **Held lobby events.** The events held at the frozen boundary are kept until
  the switch is `Protected`, and only then discarded (counted by
  `HostSwitch::superseded`). While it switches, the host also holds each
  roster `Left` it reads and the roster's reliable traffic (within the
  boundary's bounds).
- **A failure before the pin falls back to the unarmed lobby.** If the
  runtime cannot be built, or the switch fails after `Switch` and before the
  pin succeeded (the pin still refused at the 10 s budget, the pair link lost,
  any terminal error), the host drops the armed runtime, undoes arming as a
  failed arming attempt does (`ArmSave`: the security clock and its anchor,
  the controller and authority keys, and the bots' arming, so `bots.update`
  plays natively again and nothing ever ran it while armed), thaws the lobby
  with every held event replayed in order (so the humans whose ordinary links
  left are departed: no ghost seats), and tells every roster human whose link
  is still up. It reports `Unprotected { reason }` and the room plays on
  unarmed. A client whose re-dial fails or never completes waits
  `SWITCH_REJOIN_GRACE_MS` (1 s) past its 10 s budget, so a failed host has
  thawed, then `take_client` is a fresh session (`ClientSession::rejoin`: the
  same name, style, relays and presence signer) on an ordinary join at the
  same address: first with the token from `Switch`, then, if that join fails
  before it connects, with the token the device joined with. The second
  token covers a `Switch` token that no longer admits; a tampered token never
  makes it dial another address. A room that was closed at the switch (a
  full lobby) is reopened by the thaw's replayed `Left`s. For
  `SWITCH_TOKEN_HOLD_MS` (the 10 s budget plus the 1 s grace) from the thaw,
  that reopen, and the close when the last rejoin fills the room again, use
  Fray's `set_open_keeping_token`, so the `Switch` token still admits every
  rejoin. After the window each open or close rotates the token again, as
  natively. It shows the same host on `ConfirmHost`; the app
  confirms it and the session is seated natively. Its state is `Unprotected`
  with "Rejoining the lobby unarmed".
- **After the pin, nothing returns to the lobby.** Once the listener is
  pinned the armed room exists, so the switch always finishes `Protected` and
  `take_room` hands it over. A failure in the route window is the armed
  runtime's, logged once in `HostSwitch::route_failure`, and a missing human's
  reason then carries it. A silent standby is the soft `BACKUP_LOST` pause
  (`LivePrimary::paused`); a dropped pair link latches in the runtime (its
  admitted keys are gone, so it reads as `Unauthorized`), which the screens
  show as "backup lost". The lobby authority stays frozen (superseded) and is
  dropped.
- **Game time (for the app).** Game time pauses from the freeze to the first
  armed commit: the armed room's first batch continues from the frozen
  image's logical time (the lobby's `now` at the freeze, the armed initial
  time). The app must resume its game clock (the time it passes to the armed
  routes' `step` and to its batches) at that armed initial time, not at the
  wall-clock time since the freeze: the clients' clock offsets, synced in the
  lobby, are stale after the freeze until their next clock round. Security
  time does not pause: the first armed batch names the real monotonic time
  (at most `ARMED_FIRST_COMMIT_MAX_MS` past the freeze's arm-clock sample),
  so the security timestamps captured before the freeze keep aging.
- **Bluetooth.** An armed room seats no new players (`accept_pending` refuses
  and a LAN `Hello` is refused as `InProgress`), and the switch closes every
  newcomer before the pin; that is unchanged.
- **Known gaps (v0.1).**
  - The host lists only missing routes, not prepared standby links. A client
    whose standby link failed knows it and reports itself unprotected, but the
    host lists it as protected. Closing this needs a new pair-link record from
    the standby, which v0.1 does not have.
  - A client whose re-dial failed while the host did pin falls back to an
    ordinary rejoin that the pinned listener refuses; that device rejoins when
    the match ends.
  - Lobby changes made during the freeze (a handicap, style or ready change)
    are dropped at a successful switch; the player makes them again in the
    armed room.
  - A device that was not given `ClientArming::rejoin` refuses `Switch` and
    stays on its ordinary link (then a straggler).

### Tests (`tests/migration.rs`, real QUIC)

Four remote humans (the standby device and three others) and three bots, with
a playing phone host's own seat where noted. Arming, the bundle and the switch
all run over the room's messages on one runner clock; the devices' sessions are
held at the frozen time across the switch, and the armed room then commits from
that time on.

- `a_network_built_room_switches_protected_and_every_survivor_resumes_at_takeover`
  (a): every device ends `Protected`; the three remote humans hold prepared
  standby links, the standby device its own-seat route. Armed commits run
  into the match (balls on the field). The original then hangs (never polled
  again, nothing closed), the standby promotes on its watch, and the three
  survivors and the own seat recover and resume in term 1. In one run: switch
  56 ms, watch 199 ms, each survivor resumed 246 ms after the hang (own seat
  245 ms).
- `a_client_that_ignores_the_switch_is_reported_unprotected_and_departs_at_takeover`
  (b): the straggler is told `Unprotected` and closed at 5 s; the host lists
  only it; at the takeover it departs while both survivors resume (512 ms).
- `a_client_whose_standby_link_fails_reports_unprotected_and_the_room_proceeds`
  (c): the standby refuses the forwarded token; each remote client reports
  `Unprotected` and keeps its route, the host lists nobody (the known gap),
  and ten armed commits land.
- `a_peer_joining_between_armed_and_the_pin_is_not_seated_armed` (d): a
  stranger that joined after `Armed` is closed; the armed roster stays the
  four humans and four routes attach.
- `a_tampered_armed_or_certificate_is_refused_by_the_client` (e): a flipped
  `Armed` and a flipped cert0 are refused; neither device closes its link or
  begins a switch, and the host's genuine bundle then switches both.
- `a_playing_phone_host_switches_armed_and_its_player_departs_when_it_dies`:
  the host's own seat is attached with `HostSwitch::attach_own` and plays the
  armed commits; the phone host hangs with its seat, the remote survivors and
  the standby's own seat resume (512 ms), and the host's player departs.
- `a_switch_before_the_standby_bootstrap_is_ready_switches_once_it_is`: the
  standby device's bootstrap is held (`hold_bootstrap_for_test`) until
  `Switch` reaches it. `Switch` waits unverified with the ordinary link open;
  once the bootstrap is released it verifies in the same poll, every device
  ends `Protected` and ten armed commits land.
- `a_standby_bootstrap_failing_after_an_early_switch_keeps_the_device_in_the_lobby`:
  as above, but the held bootstrap's pair link then drops
  (`drop_pair_link_for_test`). The device reports "Arming failed", never
  switches and keeps its ordinary link; the host reports "The pair link
  failed during the switch" and thaws the lobby, the three others rejoin it,
  the lobby seats all four once each, and an unarmed match starts.
- `a_substituted_standby_record_admits_no_one_and_the_room_proceeds`: the
  host's `Standby` record is replaced with an attacker's LAN endpoint (its
  own key, address and token). Fray refuses to serve this session's standby
  role under another key, and a Fray endpoint refuses the session-bound hello
  before it sends any welcome, so the client's key pin (`HostUnverified`) is
  not reached: each remote client's standby dial is refused, retried and
  fails at the 10 s budget; the attacker admits no one, each client reports
  `Unprotected` with its route kept, and ten armed commits land.
- `a_client_re_dialling_after_the_route_window_attaches_and_keeps_its_seat`:
  a client re-dials 7 s after `Switch`. The host lists it ("did not
  reconnect") and hands over the armed room; the app attaches the late
  connection with `LivePrimary::attach_route`, its park is cancelled, and it
  is still seated, its intents committed, 32 s after the pin.
- `a_client_gone_during_the_freeze_is_parked_at_the_pin_and_departs_after_thirty_seconds`:
  a client's ordinary link drops after `Armed`, while the lobby is still
  frozen. It is listed ("did not reconnect"), was parked at the pin, the
  attached seats are not parked, and it departs in the batch staged just over
  30 s after the pin (30 036 ms in one run), retired with the revision moved
  on. The room never pauses.
- `a_switch_failing_after_switch_thaws_the_lobby_and_every_client_rejoins_unarmed`:
  a straggler changes its handicap during the freeze (held at the frozen
  boundary). The standby's pair link drops 1 s after the others closed their
  ordinary links. The host reports "The pair link failed during the switch",
  undoes arming (a new attempt is not refused as "already armed"), thaws the
  lobby with the held change replayed and the leavers departed; the three
  clients rejoin about 11 s after `Switch`, the lobby seats the four humans
  once each with the straggler at handicap 13, and an unarmed match starts on
  every device with the bots running natively.
- `a_pin_refused_until_the_deadline_thaws_the_lobby_and_every_client_rejoins_unarmed`:
  the same fallback from a forced pin refusal (`refuse_pins_for_test`); the
  straggler, closed at the leave deadline, is departed by the thaw.
- `a_standby_lost_after_the_pin_pauses_the_armed_room_and_nothing_is_thawed`:
  the pair link drops right after the pin. The host still reports
  `Protected` with the route failure in every missing human's reason,
  `take_room` hands over the paused armed room, and the lobby stays frozen
  with all four humans.
- Mutations, each failing a test: acting on a refused bundle (e: "a refused
  bundle closed the link or began a switch"); pinning without closing the
  stragglers (b: "could not be pinned"); the missed-switch listing disabled
  (b: `left: [] right: [7]`); no park at the pin ("the never-attached client
  was not parked at the pin"); no unpark at attach ("an attached seat stayed
  parked"; for the late attach, "the late attach left its player parked");
  a failed bootstrap keeping its pending `Switch` ("the standby device
  switched after its bootstrap failed: Switching"); the held events cleared
  at `Switch` (the straggler's handicap 10, not 13); thawing after a
  route-window failure ("a pinned room is never thawed").
- The LAN token at the switch (the listener closed and reopened after every
  device joined, so the join-time token no longer admits anyone):
  - `a_token_rotated_after_the_join_still_re_dials_protected`: all four
    devices re-dial with the token from `Switch` and end `Protected`, with
    four routes.
  - `a_tampered_switch_token_fails_the_re_dial_and_the_device_falls_back`: a
    device given a genuine bundle and a `Switch` with a wrong token re-dials
    its own join address, is refused at admission ("could not be rejoined"),
    falls back and is listed unprotected; the other three switch protected.
  - `a_switch_failing_after_a_token_rotation_still_rejoins_every_client_unarmed`:
    the switch then fails before the pin; each fallback rejoin, with the token
    from `Switch` first, lands in the thawed lobby.
  - `a_wrong_switch_token_before_a_failed_pin_still_rejoins_with_the_join_token`:
    the fallback after a wrong `Switch` token is refused once, then rejoins
    with the join-time token.
  - Mutations, each failing a test: re-dialling with the join-time token
    (`a_token_rotated_…`: the host lists all four, `left: [4, 5, 6, 7]
    right: []`); a fallback with the join-time token only
    (`a_switch_failing_after_a_token_rotation_…` stalls, "could not be
    rejoined"); a fallback with the `Switch` token only
    (`a_wrong_switch_token_…` stalls).

## Current native checks

From the game workspace:

```sh
RUST_TEST_THREADS=1 cargo test --locked -p twang-session --test migration -- --nocapture
```

The target currently exercises actual localhost QUIC, signed synthetic Signet
credentials through the existing verifier, an eight-seat native lobby with a
local creator, wrong consent/state binding, and actual-UTC expiry before private
state release or a second native restore attempt. Fixtures explicitly freeze
native updates and supply human capability votes from their synthetic runtime
keys. These are bootstrap checks; they do not terminate a game host process or
measure authoritative recovery time.

Arming over the room's links (real QUIC, synthetic identities):

- `arming_runs_from_ask_to_armed_over_room_messages_on_a_dedicated_host` and
  `a_playing_host_signs_its_own_seat_and_arms_over_room_messages`: Ask to Armed
  with the production standby address; the image (authority and bots) is
  byte-identical across phase 2; a `SetHandicap` sent during the freeze is held
  and applied only after the thaw.
- `a_declined_ask_leaves_the_room_unarmed_with_a_reason`,
  `a_decline_in_phase_two_refuses_and_releases_the_lobby`,
  `a_pair_link_failure_in_phase_two_refuses_and_releases_the_lobby` (after
  each release the held message applies, the bots run natively and the lobby
  epochs resume).
- `an_online_code_room_refuses_arming_with_a_visible_reason`,
  `bluetooth_refuses_arming_on_the_host_and_on_the_device` (an all-virtual room:
  the host refuses before sending; a device asked and offered anyway refuses
  and declines).
- `a_bad_capability_ack_leaves_the_room_unprotected_naming_the_client`,
  `a_client_that_never_acks_times_out_unprotected_and_releases_the_lobby`,
  `a_capability_ack_after_the_window_is_a_timeout_naming_the_client`.
- `a_forged_consent_from_another_seated_peer_is_refused`,
  `a_client_refuses_to_ack_a_setup_without_the_standby_consent`.
- `a_failed_finish_tells_every_client_and_a_later_attempt_arms`.
- `every_lobby_control_is_refused_while_the_lobby_is_frozen`,
  `a_player_joining_while_arming_leaves_the_room_unarmed_and_is_seated_after`,
  `an_unselected_peer_flooding_migration_parts_is_cut_off_at_its_hold_bound`.
- `a_willing_from_before_the_ask_is_ignored`,
  `phase_one_gives_up_after_60_s_without_an_answer`,
  `cancel_releases_the_lobby_and_after_armed_does_nothing`.
- Unit tests in `lobby.rs`: a held `Left` outside a full cap replays once at
  the thaw, a peer over its budget is closed alone, a held `Joined` on any path
  is seen, and wire reasons are cut to their bound.
- Mutations, each failing a test: the frozen authority processing updates; the
  client skipping descriptor verification; a consent from an unselected peer
  accepted; `finish` marked done before its fallible steps; a control (`kick`)
  running while frozen; `finish` passing with a held `Joined`; a `Left` not
  held outside the cap; a `Willing` queued before the `Ask` accepted.

## Owned original runtime

`migration::LivePrimary` consumes the original bootstrap, frozen native host and
BotCrew, and the original runtime identity. It retains the same pair connection,
framing and receive queue. Read accessors expose the native state; staging is the
only mutable authority path. `stage` works on fresh private runners and returns
false while a previous batch waits for a receipt. `poll` adopts the complete
runner only after the matching certified commit, then returns proven outputs,
transport controls and selected view cuts for the caller's verified queues.
The caller must refresh those queues against the committed Primary before
retiring selected views.

The runtime checks the shared replay fault latch and the existing actual-UTC
admission policy before callbacks and publication, including its own runtime
approval. A native callback can run once plus one fresh retry; callback bounds
faults cannot enter adaptive input-capacity retries. A paused original may still
learn the genuine signed fence. Consuming it then exports its exact warm
recovery connection, framing and deferred ingress. A local pause cannot grant
that handoff or reopen publication.

### The backup-lost watch

Standby loss pauses the armed room, and only Fray's standby-progress watch
decides it. Every `poll` (and `status`) samples the watch after reading the
pair link. It reports `Paused` once 200 ms of runner time pass without
standby progress: a receipt whose game time advanced or, while both sides are
`Activity::Idle`, a Pulse answering a probe.

- **Activity comes from the committed game** (`game_activity`). `Advancing`
  only while game time runs: a match counting down or playing, its
  end-of-match grace (`Ending`, whose 1 s results timer runs while the driver
  commits every frame), or a 3-2-1 (in the lobby or on the results screen)
  counting to its start. The lobby, the results screen and the armed lobby
  before the first commit are `Idle`. `LivePrimary` sets it from its native state at
  construction and after each adopted commit; `LiveStandby` sets the activity
  its Pulses carry from the restored image at construction and from each
  installed candidate (the restore it already makes, no second one). So a live
  pulse cannot mask stalled commits during play, and Fray starts a fresh
  no-progress window when play resumes after an idle phase. `set_activity`
  remains an override until the next commit or install.
- **The pause is soft.** While the watch reports `Paused`, `paused()` returns
  `BACKUP_LOST` ("Backup lost — the room is paused"); it is not latched and
  clears by itself at the next `Live` sample. The original keeps polling,
  probing, staging and retrying meanwhile. That is safe because nothing
  commits without the standby's receipt. A genuine fault still latches, is
  what `paused()` reports, and stops the watch samples, so the real reason is
  never overwritten. Once the original learns the promotion, recovery owns
  the room and `paused()` no longer reports `BACKUP_LOST`.
- **No game-side stall tolerance.** A runtime that stalls itself is covered by
  Fray's deferral ("a local stall is not peer silence"). Fray grants it only if
  a probe went out within 200 ms before the gap. The original's driver probes
  on every frame, in every phase, a batch pending or not (`probe` coalesces to
  Fray's 50 ms pacing); a driver that forgets risks only a false soft pause.
  The standby probes inside its own `poll`, at the same pacing, because a
  missing probe there could let its watch expire on an idle, healthy original
  and cause a false takeover.
- A batch waiting for its receipt is resent every 150 ms of runner time,
  refusal or not: under the watch's 200 ms, so a lost receipt is resent before
  the room pauses. Pair-link frames the original refuses as `Stale` or `Gap`
  are dropped and counted (`refused_frames`), never latched; so is a duplicate
  receipt a retry caused. Fray itself ignores and counts the two harmless late
  frames, so they are no refusal on either side: a valid answer read after its
  probe's 200 ms window (`late_answers`, as after a stall) and a late chunk of
  an expired transfer (`late_chunks`). Every `Stale` the standby sees is a real
  fault, such as a candidate whose index or parent does not follow its
  receipt: it stops replication (`OriginalLink::Rejected`), and the standby
  stops probing, so its watch expires and takeover stays possible.

Fixtures over the real pair link: an idle lobby stays unpaused for 700 ms on
lobby commits alone and 700 ms on answered probes alone; a standby whose driver
never probes keeps a fresh watch on an idle, healthy original and refuses to
promote; a receipt lost mid-race is resent and commits within about 200 ms,
never pausing within 200 ms of the receipt that last refreshed the watch
(measured from a mark taken just before the poll that read it: the watch
stamps a receipt before the commit is adopted, so the commit's own
observation is a few ms late under load); an idle lobby that
starts a race commits its first batches unpaused; a standby that stops reading
for about 300 ms mid-race pauses the room, which then commits again and clears
the pause by itself; a missed promotion pauses the original about 200 ms after
the standby's last answer and the pause persists (the original stages, nothing
commits) until the late `Promote` closes it; a candidate with a wrong index or
parent makes the standby `Rejected`, unlatched, and it promotes once its watch
expires.

The current actual QUIC fixture continues four native transactions through this
owner after activation and verifies unchanged visible state before receipts.
It also injects a native fault and a signed fence using a synthetic elapsed
watch sample. Humans remain frozen; their normal endpoints, app UI, continuous
clock sampling and automatic loss/recovery routing still require integration.
The fixture does not establish active-match physics or takeover performance.

## Owned standby runtime and obsolete ingress

`migration::LiveStandby` consumes the standby bootstrap and the standby
runtime identity. It owns Fray's standby actor (and so the sequencer), the
armed certificate, the same pair listener and channel, deferred ingress and
early roster events. Construction checks both runtimes' actual-UTC admission
and restores the installed image once with the standby's own services.
The standby's own approval is checked before and after every native restore
attempt. The original's approval is checked before every frame and send.
Each candidate is installed only after an exact fresh restore, and its receipt
is released only after installation. Fray makes the single fresh retry; a
second fault fails the actor. The two kinds of fault are kept apart. The
standby's own admission, listener, clock, bounds and restore faults latch, and
a latched standby cannot promote. Loss, expired admission or protocol rejection
on the original's side moves `OriginalLink` out of `Live` instead. That stops
replication without a latch. `intake` only queues frames. `promote` takes no
more frames from the network. It needs the standby's own admission and either
an expired watch or a lost original transport. A refusal before the actor is
consumed hands the standby back. `promote` closes term 0 at the last installed
commit, signs `Promote`, and returns `PromotedStandby` with the owned
`Recovery` and the warm term-1 link. The promoted standby releases nothing,
not even `Promote`, to an original that is no longer admitted.

The standby prunes a departed member's prepared links when membership
changes, so a member who left receives no membership certificate and no
`Promote`.

Once an endpoint has learned the promotion, term-0 frames for the pair session
are obsolete. Candidates and deltas are refused without restore, install or
receipt. Receipts, liveness and capability records have no effect. Both are
counted in `ObsoleteIngress`, never applied. Term-1 frames (and anything which
does not decode) stay queued, in order, for the recovery link, where the channel
applies its usual checks. `LivePrimary` drops its pending batch on `Promote`,
never adopts it, clears a soft backup-lost pause, and then refuses staging,
probes and activity changes. Its
recovery link carries only the frames that remain after this filter.

The actual QUIC fixture replicates 233 native commits through the owned standby.
It compares the standby's restored runner with the original's runner after
every commit. A queued candidate for C+1, a pending liveness reply and a
delayed signed term-0 capability ACK all reach the promoted standby and are
ignored, with an unchanged state hash. A delayed term-0 receipt sent to the
closed original is ignored there too. The original's native state stays at C.
A second fixture lets the original's pair-link approval expire mid-match. The
standby restores nothing more and still promotes at the last commit.
A retained bot `BallArrived` intent is still in the closed image after security
revalidation and bot replay. Its drain is blocked. Fray requires the standby
device's own human seat to apply its committed replay before any input round,
and that seat has no Twang endpoint yet. The watch expiry and recovery clocks
are synthetic. Humans stay frozen. The fixture shows no exactly-once drain,
player application, process kill or recovery timing.

## Player routes (protocol v13)

Since v13, armed rooms carry player traffic on Fray player routes.
`PROTO_VERSION` is now 15. A client on any other version is refused with the
existing `Reject { reason: Version }`, and a plain (non-migration) QUIC match
still plays.

Once a room is armed the arming runner detaches the ordinary remote links and
pins the room (`QuicHost::pin_player_routes`): Fray then admits only links that
prove the signed root, the term-0 `Player -> Original` role and a member key.
Each human rejoins with `net::join_player_route`, which pins `root.host`.

`migration::HostPlayerRoute` claims the human's one initial route on that
connection for `LivePrimary`. Before framing is claimed it reruns the game's
admission on the actual Identify metadata and refuses the original host's own
key. Every frame is capped at 1024 bytes, the peer's admission is rechecked,
only signed player controls are accepted, and an intent or view must decode as
a current-version `ToHost` before it reaches the `PlayerQueue`. Outputs leave only through
`publish`, for the just-adopted receipt, as verified `CertifiedOutput`s;
`HostAuthority` never sends on these connections. A stale or forged record is
refused before anything is held or sent, and the route stays live. The caller
must then publish that commit's correct records, or treat the route as failed:
a later publish would leave a delivery gap that the client refuses.

### Local seats on the real player path

- **The standby device's own player** joins like any remote human: an
  ordinary `Player -> Original` route, admitted on the network (only
  `root.host` is refused there). Its `PlayerEndpoint` is built with
  `new_with_sender` on the standby runtime's sender counter, so its controls
  and the standby's records share one issuer namespace. At a takeover the
  endpoint's own journals become the successor's own seat (`OwnSeat`), and
  its in-flight intents drain once.
- **The original phone host's own player** runs in process through
  `HostSelfRoute`: a `PlayerEndpoint` built with `new_with_sender` on the
  original's sender (`LivePrimary::sender_sequence`; the route takes it
  itself and no other counter can be supplied; Fray's `new_with_sender`
  would accept another counter, so the gate test guards this), plus `LivePrimary::attach_player` on an
  in-memory channel pair bound to the session and the host key. Its intents
  and views are journaled by the host's own `ClientSession` transaction and
  checked like a remote human's; the caller stages its queue with the
  others. Its outputs leave only through `publish` for the just-adopted
  receipt and are applied once by its delivery journal; its `Applied` ACKs
  prune its outbox. It replaces the native loopback path under migration
  (the armed runner already drops the loopback hub). The route only accepts
  the original's own key, and it shares the original's replay ledger.
- **After a takeover** the original's player is absent: the successor's
  recovery departs it by native rules (elimination, its balls retired and
  rerouted), its watermark retires and its outbox records are pruned. No
  seat remains.

### Frame hitches

A batch may advance game time by at most `MAX_BATCH_LOGICAL_MS` (50).
Staging a longer span is refused (`Bounds`) before any native work and is
not latched, by `LivePrimary` or `LiveSuccessor`, and never retried smaller.
After a hitch (a GC pause, a notification shade) the driver catches up by
staging and committing back-to-back batches, `BatchTime::toward(committed,
target, security_now)`, until game time reaches real time (tested with
synthetic 40, 70 and 150 ms hitches in term 1 and 70 and 150 ms in term 0,
with no real clock stall). In term 1 a 40 ms hitch freezes no survivor,
while 70 and 150 ms hitches freeze survivors until the catch-up batches
commit. In real time the limits come first: a stall over 200 ms on the
original lets the standby take over in term 0, and a stall over 100 ms
(`FREEZE_AFTER_MS`) freezes the watching clients, survivors in term 1.

`toward` is still a clamp. Only one batch is in flight and each carries at
most 50 ms of game time, so when the commits themselves are the bottleneck
(a commit round trip over 50 ms, or a receipt held by a Wi-Fi stall) game
time falls behind real time. Unpaced, that deficit grows by the cycle minus
50 ms on every commit and nothing pays it back: at a 60 ms cycle it reached
the 250 ms game/security skew check and latched the room for good: about
1.5 s was the estimate, and measured runs latched in 0.5-0.9 s (542-882 ms,
debug test builds). So the term-0 original paces its clock instead:

- **The hold.** Each frame, before anything uses it, the driver passes its
  game time through `LivePrimary::pace(raw)`, which returns
  `min(raw, committed + MAX_GAME_GAP_MS)` (250 ms). The driver adds
  `raw - game` to its clock's shift, as it does for the hold across the
  switch, so game time stops at the cap and runs on continuously from there:
  it never runs more than 250 ms past the commits and never jumps. Security
  time is not paced: it stays the real monotonic clock.
- **The re-anchor.** The hold is intentional frozen time, which the design
  excludes from game time only. `LivePrimary::stage` declares all of it taken
  since the previous batch in the next one (`BatchTime::held_ms`; every other
  stager declares 0). The native check (`HostAuthority::migration_batch_clock`)
  first refuses a hold larger than the security time since the previous
  batch's sample, then moves its anchor's security component on by the hold,
  `(game0, sec0 + total held)`, and applies the two-sided 250 ms bound
  against that anchor as before. The moved anchor is authority state, so the
  committed image carries it: the standby restores it with the candidate, the
  original adopts it with the commit, and a revalidated takeover starts its
  own clock afresh as before. No checkpoint field was added. Security times
  keep ageing on the real clock, so no authentication lifetime is extended.
  The first batch of a clock anchors on its own sample (the whole freeze is
  already excluded there): its hold is bounded but not added.
- **The behind pause.** A capped clock whose game time has also stopped (no
  commit moved it on for `FREEZE_AFTER_MS`) is the soft behind pause,
  `LivePrimary::behind()`; the app shows "Waiting for the backup…", or
  "Getting the backup ready…" when it began before 300 ms of the match had
  committed (the wait on the match's first batches). It is not a latch: polling, probing, retrying and staging go on.
  It clears by itself once the commits bring the lag down to 200 ms, or once
  they have moved game time on for `BEHIND_CLEAR_MS` (250 ms) with no such
  stop: a commit cycle over 50 ms keeps the clock at the cap for good, but the
  game runs on, at about 50/cycle of real speed, so that is not a pause. It is
  masked once a fault latched, after `Promote` and after close.
- **Real faults still latch.** A skew past the 250 ms bound after the
  re-anchor (a hold not declared, a game clock ahead of security time, or a
  hold over the elapsed security time) is unintended, and staging fails with
  the skew diagnostic and the authority pauses.

Tested with a receipt held 400 ms on the pair link and a steady 60 ms
commit cycle on the real runner clock (security time is not game time
there), in the crate and in the app. The headless host paces the same way
and reports `behind` and `caught_up` events and a `behind_pauses` count.

The clients bound their own lead over the commits. A client's host time is
its local clock plus an offset fixed at its last sync round (every 5 s,
`SYNC_EVERY_MS`), and pongs carry the batch's game time. A hold does not move
that offset, so after one a client reads host time ahead of the commits by
the held time until its next round. A takeover cuts a client at its last
frame and corrects by its host time there minus C, and Fray refuses a
correction over 250 ms (the own seat then falls back to the unplayed rebase,
a remote survivor ends). So:

- **The bound.** Under term 0, right before every frame a client runs (a step,
  or a received output, since each runs a whole client frame whose clock
  ticks and whose sync round can complete), `ClientPlayerRoute` keeps the
  client's host-time estimate within `[newest, newest + MAX_LEAD_MS]` of the
  game time of the newest committed progress it saw, by moving its clock
  offset (`ClockSync::bound`). It runs in every state, lobby and results
  included (the lobby cut has the same 250 ms cap), and on every term-0 client
  that has seen progress, the standby device's own seat included. It moves the
  offset only when a frame follows, so a remote survivor's cut (its last
  frame's local time through its clock as it stands) still reads the host
  time that frame used. `MAX_LEAD_MS` is 200: under the 250 ms cap with a
  margin, above the lead of normal play (the commit round trip plus one way).
- **The resync.** The first pull-down of an episode restarts the client's
  sync round (`ClockSync::restart`: an open round is aborted, the offset
  holds until the fresh one completes). The round runs in the background and
  its pongs carry the held game time, so it measures the offset the hold
  left. The episode ends on a frame inside the bound with no round open, so a
  bound that flaps never aborts the round it asked for. The client never
  freezes for it. No serialized field was added.
- **The own seat's cut.** The standby device's own seat is cut at its last
  stepped frame, at the host time that frame recorded (`RemoteSide::last_host`
  in the app, `OwnSeat::ready_at_host`), not at that frame's local time read
  through the clock at the barrier: a frozen seat still runs a client frame
  for each output it receives (an original output whose receipt an install
  already noted is not fresh progress), and a sync round completing there, or
  the bound, would otherwise move its cut. A seat whose last stepped frame
  ran unsynced has no host time recorded: the app cuts it with
  `ready_at_host` at C itself, so it confirms exactly 0 however its clock
  moved since (a sync round completing in a frame it received while frozen
  cannot change that). The `Unauthorized | Bounds` fallback to
  `ready_unplayed` stays.

C is at least the newest progress a client saw, so the bound keeps the upper
side of each correction (the cut frame's host time minus C) at most 200 ms
after a hold of any length, and while commits flow the cut moves on with
them. Two limits. A sync round that completes inside the cut frame escapes
the bound, because the bound runs before that frame's own clock work (see
the known gaps below). And the lower side is not bounded by this mechanism: the low
clamp only gives a correction of at least `newest - C`, so a negative
correction is as large as C leads the newest progress the client saw, and
nothing here limits that. Fray refuses a correction over 250 ms either way.
Tested in the crate (a 700 ms commit stall that holds the clock 450 ms,
mid-match and in the lobby: every cut measured within 200 ms after every
frame and commit, with the tests asserting the 250 ms cap; the own seat's
cut unmoved by a round that completes while it is frozen) and in the app
(the host killed right after, and 100-250 ms after, a 450 ms backup stall,
mid-match and in the lobby: every survivor resumes, each correction accepted
and within 250 ms). In the armed lobby, where no client freezes, a client
keeps running until the standby's `Promote` reaches it, so its cut sits at
the bound (measured 198-200 ms; 224 ms before the bound, with no stall).

The bound also holds unprotected term-0 clients (a client whose standby link
failed gets no certificates and sees progress only from outputs). Without it
they drift seconds ahead of the commits on any commit cycle over 50 ms. The
cost is unmeasured: in a sparse phase (the countdown, the lobby) such a client
pins at `newest + MAX_LEAD_MS` and resyncs about every 400 ms, its GO can come
up to about one commit round trip late, and it sends about 12 pings a second
instead of 5 every 5 s.

Nothing a route cannot take yet is dropped. A frame the channel's ingress rate
defers (a Wi-Fi stall followed by a burst) stays in the route's ordered ingress,
and a control the `PlayerQueue` refuses for capacity is held and offered first;
the app calls `poll` every frame and the route continues in order, so the next
intent is never a gap. On the way out, `publish` adds the commit's records to
the route's ordered tail and `flush` frames them while a send window allows (by
default `MAX_OUTBOX_BYTES` waiting in Fray's paced queue); a full send queue
keeps the tail for the next `flush`, which the app also calls every frame. An
output that cannot fit an empty send queue, a tail past `MAX_HELD_OUTPUT_BYTES`
or a pacing error latches the route visibly. `resend_retained` re-sends only
retained reliable records this route has already published; it is a retransmit
for a later reconnect and has no product caller yet. On the client,
`ClientPlayerRoute::poll` keeps deferred frames in its own ordered ingress and
returns the results already applied together with any error.

What a peer can and cannot do to the room:

- An oversized frame, a frame failing admission or framing, a non-control
  packet or undecodable game bytes latches that route only. `LivePrimary` is
  not latched.
- A validly signed control that conflicts with one already accepted under the
  same sequence or intent number (equivocation) faults the session in Fray's
  `PlayerQueue`: the room pauses at its next
  stage or poll.
- A latched route carries no more `Applied` ACKs, so that player's committed
  reliable outputs stay in the room-wide outbox until a committed departure
  retires the player. Neither a refused frame nor a dropped link is a
  departure (see "Term-0 link drops and departures" below): until a native
  removal retires the player (a host kick, or the host's departure of a player
  parked for more than 30 s), the outbox bound (`MAX_OUTBOX_RECORDS` or
  `MAX_OUTBOX_BYTES`) can pause the room.

### Term-0 link drops and departures

Decision: the drop itself never retires anyone. The route
parks, and the game's silence-based presence rules decide. If those rules
remove the player, that native removal is the departure. The game is not fed
its unarmed transport `Left`.

Decision: a player parked for longer than 30 s in an armed
room is departed by the host, as an explicit host-side departure like a kick,
in both games. This retires the player and its outbox before the outbox bound
can pause the room. A host kick inside an armed batch is the same kind of
explicit departure.

Twang's native rules never remove a silent player. Silence only clears a
ready flag: `eval_ready` (`host.rs`, `READY_SILENCE_MS` = 1500 ms) makes a
ready player not ready when it has not been heard from for that long, which
stops the 3-2-1, and it runs inside armed batches through `update`. The
presence freeze (`presence.rs`, `FREEZE_MAX_MS`, `POST_MATCH_FREEZE_MS`) only
bounds how long a client keeps the seat states of `Start` on screen. A seat is
removed natively only by the transport `Left` (`on_left`), the host's `kick`,
a misbehaving peer's `drop_peer`, or a bot making way for a person. So in an
armed term 0 a dropped player stays a member, with its native seat, until an
explicit native removal.

- On the pinned listener's `Left` for a route's peer, the app calls
  `HostPlayerRoute::link_dropped`. Intents the link already delivered are not
  lost: the route first reads every frame it still holds (one the channel's
  ingress rate deferred, a control the queue refused for capacity) into the
  queue, as Stampede reads before it parks a route. The listener has
  forgotten the peer by then, so those frames are checked against the
  persona the route attached with (a revocation still refuses them); the
  same holds while a closed connection's `Left` is still waiting to be
  polled. Whatever the rate or capacity still holds back stays on the route,
  and each later `poll` reads on. Once nothing is held the route latches
  `Closed` and is `drained()`: it is parked. Its queue is still staged, so
  every intent that reached the original is committed. A dropped route sends
  nothing (`publish`, `resend_retained` and `flush` return no wires), so the
  player's committed reliable outputs wait in the outbox.
- The park is reported to the original: `link_dropped` takes the
  `LivePrimary` and calls `LivePrimary::park`, which stamps the park on the
  original's own `RunnerClock` (monotonic, never client time); a repeated
  call keeps the first stamp. Each `LivePrimary::stage` samples that clock
  once, and every member parked for longer than `PARKED_DEPARTURE_MS`
  (30 000 ms) that still holds a native seat is departed in that batch,
  before the app's operation, through the native kick
  (`HostAuthority::migration_depart`, which is `drop_peer`: the kick that
  also works in a match, where `on_left` eliminates the seat). From there it
  is an ordinary native departure (below). A reconnect inside the 30 s would
  cancel the departure, but Twang has no term-0 reconnect: a parked player
  stays parked until it departs, and no cancel path exists to exercise.
- The standby device's own seat is a remote human in term 0 and parks the
  same way: it stays a member and a native seat, and the device stays the
  standby. A parked seat is still local to the standby device (it keeps its
  client and journals), so a takeover drives it as the device's `OwnSeat`
  like an unparked one. `SurvivorLinks::drive` decides from the image at C:
  while the standby's seat is a member, `drive` with `None` is refused with
  `Invalid("own seat is a member at C: pass its OwnSeat")` before recovery is
  touched (Fray would otherwise fail recovery with
  `Invalid("restored local client state missing")`). Only a seat that
  actually departed (parked past 30 s, or kicked) promotes seatless, and an
  `OwnSeat` passed for it is not used. A seat whose departure batch addressed
  it (below) is still a member at C, seatless, so it too is driven as the
  `OwnSeat` through recovery and the barrier. The successor's first live batch
  then retires it: staging drops the `OwnSeat` as an input source (no intent
  or view of it is fed, its mark takes no ACK), the commit retires the seat
  and `LiveSuccessor` drops the `OwnSeat`, and the device hosts seatless.
  Keeping it as an input source would refuse that batch (`Conflict` for its
  queued intent, else `Unauthorized` for its retired mark), and the
  successor's latch would lose the room.
- Staging refuses the authority's own seat as a departure: the original's in
  term 0, the promoted standby's afterwards. Bots never depart this way.
  Decision: a native removal of the hosting authority's
  own seat (its host player) keeps returning `Conflict`, so the room pauses.
  A host cannot depart its own seat while it hosts, and pausing is the
  fail-safe. No code change is planned for it.
- A departure is committed natively. A host `kick` (lobby or results), the
  30 s park departure above, or a misbehaving peer's `drop_peer` removes the
  seat inside the batch; staging finds every member whose seat the batch
  removed and commits it as a departure instead of refusing the batch as a
  conflict, so the room does not pause. An input of the leaver fed in the
  same batch is recorded in its history (which goes with the member), but
  the native authority reads it after the removal and ignores it, as it
  ignores a frame from a peer it kicked; its delivery ACK is not carried
  (its watermark retires). A departure named by the caller
  (the successor's grace departures) feeds the native authority that
  player's `Left` first among the batch's events. Either way the member
  leaves the image, its watermark retires and `membership_revision` rises.
  `LivePrimary::departed` names the members each commit retired, and their
  queues close (`PlayerQueue::refresh` returns `Closed`; the route latches).
  A retired member's queue is skipped if the app still passes it. In term 0
  no caller passes departures any more; the successor does.
- An output to a player who departs in the same batch is kept. The host's
  command and a rematch 3-2-1 reaching 0 both run before the batch's events,
  as natively, so they can address the leaver. The leaver then stays a
  member with no native seat for exactly that batch: its watermark stays and
  the revision does not move, so the output enters the replicated outbox like
  any other. The next batch retires it (revision + 1), and Fray prunes the
  record. Its queued inputs are not fed in that window. Nothing is dropped at
  staging and the room does not pause. The standby enforces the window
  (`validate_candidate_after`, which restores the installed image's runner
  for every candidate): a seatless member must be addressed by its own batch
  and must have been a seated member of the installed image, and every member
  seatless in the installed image must be gone from the candidate, whatever
  its seat. A hostile original therefore cannot seat a departed member again
  and undo a kick. The initial image has no departure batch behind it, so
  `validate_initial` refuses any seatless member there.
- If the standby takes over between those two batches, recovery keeps the
  seatless member through every drain record and removes it with the
  departures, with no native `Left` (its seat is already gone). A leaver whose
  prepared standby link stayed open is a survivor instead; it stays seatless
  until the successor's first batch retires it.
- The original installs each membership-changing certificate it learns
  (`RuntimeEvent::Membership` with a higher revision) on its pinned listener
  (`LivePrimary::route_membership`), which detaches any link the retired key
  still holds and refuses its later connections, and hands it to every route
  (`HostPlayerRoute::update_membership`). Fray's `PlayerInbox::update_membership`
  is not reachable through `PlayerQueue`; the queue closes at the retiring
  commit's `refresh` instead.
- `QuicHost::send_reliable` does not report a send failure. If Fray closes a
  peer as too slow, the app sees it leave; its outputs wait in the outbox as for
  a latched route.

`migration::ClientPlayerRoute` runs a `PlayerEndpoint` on the human's actual
`QuicClient` with its retained `ClientSession` (bound with
`migration_bind_endpoint`). Local operations journal reliable intents through
the client's atomic transaction before they are sent. Certified outputs are
applied once through the same transaction (duplicates are no-ops) and each
applied output is acknowledged with `Applied`, which lets the original prune
its outbox once a later commit carries the ACK. The standby device's own seat
signs from the standby runtime's shared counter (`LiveStandby::sender_sequence`).
`OwnSeat::new` now takes that seat's armed endpoint and its bound client, so
recovery starts from the endpoint's own journals.

The actual QUIC fixture plays at least 240 armed commits (lobby, countdown and
play) with both remote humans on their own routes and five bots, until each
human's own field has caught a ball (`BallArrived`) and thrown one
(`BallExit`) through its route. It checks that every intent is handled once
(each handled `Ping` gets exactly one `Pong`, no ledger violation names a
human's slot and lost lives match conceded goals), every output is applied
once, each human's lossy views are selected by adopted batches and relayed as
snapshots of its field, ACKs prune the outbox at every commit and the standby
image matches at every commit. The commit that starts the match meets a
stalled output path: part of it is framed, the rest waits in the route's tail,
and the stalled human's own ingress defers a retransmit burst; every output is
then applied once, in order. A stalled host meets an ingress burst past the
64 KiB allowance; the held intent commits exactly once. It also replays intent
and output frames, and checks unadmitted peers (one at a time, so the expired
member and the host's own key reach the route's own refusal) and hostile
frames from admitted peers. A second test exercises each route gate on its
own: the publish receipt check, publish and per-frame admission rechecks
(an approval revoked mid-match) and game input sanity on signed controls.
The owned-standby fixture checks that `OwnSeat::new` refuses an unbound
client, another member's endpoint and a failed endpoint. The plain client
path is unchanged. Reconnect, promotion with remote humans and the app wiring
are not covered yet.

Explicit departures run on the same actual QUIC fixture. A human parked for
more than 30 s departs on the original's real runner clock (the clock has no
setter, so that test runs about 31 s): it stays a member through every batch
staged within its grace, then retires with its outbox records, the revision
rises, the standby's next certificate reaches the pinned listener and a new
connection with its key is refused; a second human parked 10 s later (about
20 s at that point) stays a member. A host kick in the armed lobby, in the
same batch as the kicked human's own `Ready` tap, commits as a departure and
the room commits on. A takeover with the standby device's seat parked
refuses to drive it seatless, recovers it as the `OwnSeat`, confirms it at
the barrier, resumes it and hands it to the successor, while the absent
remote humans and the original's seat depart. In another takeover, the
standby device's seat is kicked in the armed lobby in the batch that feeds
its clock-sync `Ping`, so the native `Pong` addresses it and C keeps it
seatless; the original then dies before the next batch. The takeover drives
the seat as the `OwnSeat`, the successor's first live batch retires it (an
own-seat intent queued for that batch is not fed) and drops the `OwnSeat`,
both remote survivors resume, and the successor commits on.

## Remote survivors resume on the promoted standby (successor part A)

Every remote human prepares a `ControlPlayer` link to the standby's passive
listener while the room is armed (`ClientPlayerRoute::prepare_standby`). The
game's persona check runs on both ends before the link's one-shot framing.
Fray's `PlayerEndpoint::into_recovery` accepts only such a standby-bound
link, so survivors recover over it, not over a fresh join.

On promotion, `SurvivorLinks::open` announces the signed `Promote` on each
prepared link. `SurvivorLinks::drive` then runs takeover steps 2 to 6 at
frozen time C:
- resume challenges bound to each link's connection and TLS exporter (a
  proof is checked only against the challenge of the link it arrived on);
- the own seat's and the restored bots' retained cuts;
- cohort sealing, the security boundary and committed replay
  (`OwnSeat::replay`, `recover_bots`);
- sealed input rounds for survivors, the own seat and bots;
- absent departures after the drain (the original's host-player seat and any
  human without a prepared link).

A peer's frame never fails recovery: a link whose frame is refused is closed
and counted. `start_resume_host` serves the same room code as a closed room.
Strangers and ordinary joins are refused.

Clock: the client's correction is fixed when it freezes (its host-time
estimate at its last frame minus C). At the final cut,
`ClientSession::migration_rebase_clock` sets host time at the current local
time to C and restarts clock sync. It moves the field's match time by the
same correction exactly (no millisecond rounding), shifts the ghost-bumper
cooldown stamp by it, keeps counting clock-sync ping IDs and clears the
remote thumbnail cache. A field younger than the correction is clamped to
time 0 instead of refusing the rebase. Its remaining lead is under 250 ms,
inside the host's own hole-timing tolerance. At `Resume` the clock is
anchored to C again with a zero correction, which leaves the field
untouched, so the client continues from the next tick at receipt. Fray refuses a correction
over 250 ms before the client is touched, and the session stays paused.
Restored crew bots run on the authority's logical clock, which recovery holds
at C, so their correction is zero. Every restore checks that their clocks
equal C. A device-local `BotPlayer` keeps its remaining bumper wait across
the pause (`BotPlayer::rebase_for_migration`).

Traffic from roster peers on the armed standby's listener never latches the
standby or stalls the original's commits. A prepared link carries nothing
until promotion, so each such peer may hold at most 32 events and 16 KiB in
the standby's carried event queue. Nine control links at that budget stay
inside the queue's 512-record, 256 KiB bound. Over budget, only that peer's
link is closed and its queued events dropped (no ban). Its lossy datagrams
are dropped. A `Left` whose `Joined` is still queued removes both, so
connection churn does not accumulate. `LiveStandby::peer_ingress` counts
all of this.

A pinned listener runs at most two unauthenticated handshakes and refuses
the rest at the QUIC layer, so concurrent rejoins at arming and concurrent
prepared links can be refused for concurrency alone. `net::PinnedJoin`
retries such a join on a fresh connection: up to 6 attempts, a 25 ms backoff
doubling each time, and a per-attempt deadline set by the caller. A failure
while still connecting, or an attempt that has not connected by its
deadline, is retried. A refusal once the transport is up is final.

## The successor plays on, unprotected (successor part B)

After `Resume`, `SurvivorLinks::into_successor` attaches each survivor's
recovered link to Fray's `SuccessorActor` (`attach_warm_player`, bound to
the TLS exporter of its accepted final cut; the link's `PlayerInbox` is made
when its cut is issued) and returns `LiveSuccessor`, the single authority:

- **Commit gate.** `stage` stages one batch privately over the survivors'
  queues, the own seat and the restored crew bots, and prepares it. `commit`
  runs Fray's fresh restore validation and signed install, adopts exactly
  that authority, and only then frames its certified outputs to survivors
  or queues them for the own seat. `Applied` ACKs advance the watermarks
  and prune the outbox.
- **Own seat.** The promoted device keeps its seat. Fray's `LocalInputs`
  admits only keyless members, so the seat's journaled intents and views
  enter the batch game-side (`OwnInputs`, one fair share of the batch), and
  its delivery watermark advances from the outputs its client applied. An
  output leaves the seat's inbox only after the client transaction that
  applied it succeeded.
- **Input after `Resume`.** Twang has no tick-indexed input window: views
  are whole field snapshots paced on local time, which the rebase leaves
  alone, and every unhandled reliable intent was drained at the cut. The
  first frame after `Resume` therefore sends a fresh view, and the
  successor's first batch uses it (tested; a mutation that re-anchors the
  snapshot pacing at the rebase is caught).
- **Client freeze.** `FREEZE_AFTER_MS` (100, deliberately
  shorter than the standby's 200 ms term-close timeout, so a survivor's lead
  past C stays inside the 250 ms correction cap).
  Fresh committed progress is a committed receipt newer than any the client
  saw (term, index) whose logical time advanced: a replay, or a commit that
  does not advance game time, refreshes nothing. A client sees a receipt in
  a certified output or in a signed membership certificate:
  - term 0: the standby frames each prepared roster link at its join and
    sends it the certificate of every install (the original cannot sign
    one: certificates are signed by the standby key, and Fray forbids
    `Receipt` packets on a player link). The same channel later announces
    `Promote`;
  - term 1: a commit that sends a survivor no output sends it the
    successor's certificate at the installed receipt instead.
  Term 0 watches a client with a prepared link in countdown and play (the
  standby's `Promote` covers idle states); the successor watches every
  state. Driver contract: commit at least every `IDLE_COMMIT_EVERY_MS`
  (50, half of the 100 ms freeze) of game time in idle states. That is `MAX_BATCH_LOGICAL_MS`: staging
  refuses (`Bounds`, unlatched) any batch, idle or not, that advances game
  time more, so an idle commit never carries more than 50 ms; a driver that
  fell behind catches up in back-to-back batches (see Frame hitches). A frozen client runs no
  client step; network work continues and fresh progress unfreezes it. Its
  last stepped frame is the clock-correction point (the standby device's own
  seat at the host time that frame recorded; see Frame hitches). Own-seat views are
  capped at Fray's `MAX_LOSSY_VIEWS` and its inbox at `MAX_OWN_INBOX`.
- **Unprotected.** `LiveSuccessor::protected()` is false and it has no
  standby or promotion path. A resumed player refuses a new standby link
  (`SECOND_TAKEOVER_REFUSED`); frozen for `SESSION_LOST_AFTER_MS` (5000, the
  overall recovery timeout) under the successor, it ends its session.
- **Closed room.** Every fresh connection on the standby listener or the
  resume host is refused (no ban), including the absent roster key. The one
  exception is a survivor whose link dropped (or was closed with
  `LiveSuccessor::disconnect`): on the resume host's session-bound `Player`
  role it gets Fray's reconnect challenge (`PlayerQueue::begin_reconnect`
  with the successor's membership certificate), proves its retained
  journals (`finish_reconnect`), and its unACKed reliable outputs are
  replayed in order. A second connection never evicts a live (proven)
  link; a stranger and an absent or departed key are refused. An unproven
  reconnect is not live: the successor closes it after
  `RECONNECT_PROOF_MS` (1000) without a proof, so it cannot hold the key at
  the transport (one connection per key), and a fresh connection for the
  same key replaces it with a fresh challenge. The client side is
  `ClientPlayerRoute::reconnect`; its policy after `Resume` is the
  successor's (term 1, the promotion pinned).
- **Departure after a timeout.** A survivor with no proven link (dropped,
  or challenged and not yet proven) for `RECONNECT_GRACE_MS` (5100: its
  client has ended its own session by then, after `FREEZE_AFTER_MS` plus
  `SESSION_LOST_AFTER_MS`) departs in the next batch, measured in security
  time. The batch runs the native `Left` first (in a match: elimination,
  its balls retired and the respawns rerouted), removes the member and
  retires its watermark, so Fray prunes its outbox records. An output that
  batch addresses to it is kept and retired by the next batch, as in term 0. Its outbox is bounded by the grace, not by the session.
  `SuccessorCommit::departed` and `SuccessorIngress::departed` count only
  these grace departures; a survivor's own native `Leave` is counted in
  `left`.
- **Results and rematch.** The match plays to its natural end with the
  same code, session, match and seats. With nobody ready nothing starts.
  The existing ready permissions are unchanged: once every human readies
  (the own seat through `own_frame`), the native rematch 3-2-1 starts the
  session's next match (match ID + 1) with the same seats, under the same
  successor and the same freeze rule.
- **Own-seat frames.** `LiveSuccessor::own_frame` applies the seat's inbox in
  transactions of up to `MAX_BATCH` outputs, then runs the frame's own step.
  An output leaves the inbox only once its transaction succeeded. A frame
  that fails part-way (a later chunk or the own step refused; the app logs it
  and plays on) keeps what its successful transactions did: their outputs are
  not applied again, and their session events surface first in the next
  frame's `OwnFrame::events`. A failed transaction changes nothing and raises
  no event (tested: an own step refused after every commit, each event still
  surfaces once).

In term 0 a member's newer prepared standby link replaces its older one
(the key is authenticated; the older link is closed), so a client that
re-prepares before the standby sees the old link's `Left` keeps getting
each install's certificate.

The armed standby also closes a roster peer that sends only lossy datagrams
(`PEER_LOSSY_DROPS`, 16), so such a peer costs bounded work.

Not yet:
- full challenge/response pulses (certificates stand in; a term-1
  pulse responder needs a Fray change).

## App wiring

`app/src/online/armed.rs` (a child module of `online/session.rs`, so it
drives the match's private parts) wires the session layer above into the app.

- **One owner.** The `OnlineMatch` that the lobby, game and results screens
  hand on to one another owns one `MigrationRole` (`Plain`, `ClientArming`,
  `ClientSwitch`, `Remote`, `Recovering`, `HostArming`, `HostSwitch`,
  `HostArmed`, `Takeover`, `Successor`, `Ended`). Only the role mutates the
  client and the authority. The app keeps owning the `ClientSession` (every
  route borrows it per call) until a takeover hands it to the promoted
  device's `OwnSeat`; `me()` then reads the role's client. Screens read
  `me()`, `authority()` (the armed `LivePrimary`'s, or the successor's),
  `lobby()` and `migration_state()`. `client_command` (now `'static`) runs at
  once in the plain and arming roles; in an armed role it is queued and runs
  inside the role's next journaled client step (it returns `R::default()`, so
  a `place_bumper` tap reads `false`); so does `set_touches`. `start`,
  `to_lobby`, `kick` and `end_early` are staged in the next armed batch (an
  operation carries data only); bot changes and `accept_pending` are refused
  while armed. The join screen's first commands and `MatchDriver` go through
  the same boundary.
- **Setup.** The lobby screen calls `enable_migration(online.arming_setup())`
  on a hosted room; the join screen joins with `OnlineMatch::join_quic`,
  which shares the QUIC link between the `ClientSession` and `ClientArming`.
  A Nearby join passes the beacon's code, address and token (the re-dial); a
  code join passes the code only; an address join passes the address and
  token and no code (`ClientArming::by_address`): it takes the room code from
  the host's `Offer`, which arrives over its admitted link
  (`consent_lobby_offer` binds the host-signed descriptor to that code and to
  the link's host key; a `Setup` before any offer is checked without the
  code), so it can be chosen as the backup, and its promoted standby resumes
  the room on that code (`ClientArming::room_code`). A Bluetooth join has
  neither, so that device cannot arm (the coordinator also refuses a
  Bluetooth link).
  `HostAuthority::peer_of_slot` names the chosen backup's peer.
- **Frame order.** `advance` (every frame, on whichever screen holds the
  match) drives the role at the session time:
  - host arming and switch: `host.update` (a no-op once frozen), the bots
    only while the lobby is not frozen (never while armed), the own player at
    the held time, then the coordinator on the room's listener
    (`HostLink::with_lan`). At `Protected`, `attach_own` before `take_room`.
  - host armed: the own seat's `HostSelfRoute::step` (the queued commands),
    `probe` every frame in every phase, `poll` (`Committed`: refresh, discard
    the selected views and publish to every route and the own seat;
    `Membership`: `route_membership` and every route; `Promoted`:
    superseded), the pinned listener (frames, `link_dropped` on `Left`, and a
    late re-dial's `Joined` attached with `LivePrimary::attach_route`), the
    routes' `poll`/`flush`, the own seat's `poll`, then one batch at
    `BatchTime::toward(committed, game, security)`, `security` being the real
    monotonic clock (see Time).
  - standby device: `LiveStandby::poll` until nothing is queued (each
    installed receipt goes to its own seat's `note_standby_install`), then
    the latch, then `promote` once `expired()` or the original `Left`, then
    its own seat's route. After promotion: `SurvivorLinks::open`, the
    member-at-C check (a seat still a member at C is driven as the `OwnSeat`
    from the route's parts), `start_resume_host` on the same code, `drive`,
    `barrier` + `OwnSeat::ready`, `drive_barrier`, `resume` +
    `OwnSeat::resumed`, `into_successor`.
  - client: `ClientArming` (with the events `ClientSession::update`
    returned), `ClientSwitch::poll` (no session update while it switches),
    then the route: `poll` (outputs), `step` (the queued commands),
    `watch_standby` → `recover` → `RecoveringPlayer::step` → `into_resumed`.
  - successor: `poll`, `own_frame`, then stage and commit (up to 8 batches of
    at most 50 ms per frame), `flush`.
- **Time.** Session time (`now()`) is held from the freeze (the host) or the
  first frozen arming state (a client) and released forward at `Protected`, so
  the armed room resumes at the frozen image's time; a failed attempt
  releases it to the clock. The armed host stages at `max(session, armed
  initial time)` with the security time on the real monotonic clock (the
  session clock without the hold or its shift, from the frame's own sample so
  a slow frame adds no skew), the clock the native host
  stamped its security times on before the freeze. Game time is held across
  the freeze; security time is not (the design's rule: pausing or rebasing
  game time never extends an authentication lifetime). So the first armed
  batch carries the whole freeze as security time, and every security
  deadline that fell inside it (a heartbeat epoch, a presence or approval
  expiry, a minimum gap) fires in that batch, at its real time. The crate
  accepts a first term-0 batch at most `ARMED_FIRST_COMMIT_MAX_MS` (30 s:
  consent, activation, the switch's pin window (leave plus route) and its
  route window after the pin, plus 5 s for the first commit) past the arm-clock sample taken at the freeze; it was 5 s,
  which paused any room frozen 5 s or more. From that batch on game and
  security time move together within the 250 ms skew budget, except for the
  pace hold, which each batch declares and the anchor absorbs (see "Frame
  hitches"). The armed host paces its session time to the commits first
  every unpaused frame (`LivePrimary::pace`, the hold added to the shift),
  and takes the security time from the frame's sample before that. (Most crate fixtures never freeze: they pass security time equal to
  game time. The pace tests run both on the real runner clock.) The successor stages at `C + (session − Resume)` with the
  security time on the runner clock from `Resume` (`sec0 + (game − C)`):
  recovery committed its security boundary on that clock, so game time there
  would run backwards and be refused (`Bounds`).
- **States and actions.** `MigrationState`: `Idle`, `Asking`,
  `ConsentRequested`, `Arming`, `Armed { unprotected }`,
  `Unprotected { reason }`, `Refused { reason }`, `Paused { reason }`,
  `Recovering`, `Resumed` (3 s), `UnprotectedAfterTakeover`. Actions:
  `choose_backup(slot)`, `answer_consent(yes)`, `cancel_arming()`. The
  coordinators' refusals (an online code, a Bluetooth player) keep their own
  words. Both the soft `migration::BACKUP_LOST` pause and a latched dropped
  pair link (`Unauthorized`/`Closed`) read "Backup lost — the room is
  paused". The soft behind pause (`LivePrimary::behind`), ranked after it,
  reads "Waiting for the backup…" ("Getting the backup ready…" at the start
  of play): a short wait, titled as such rather than "Room paused". A client that missed the switch reads `Unprotected` with the
  host's reason. A latched standby is dropped at once ("This phone can no
  longer take over"): the device is an ordinary unprotected client and takes
  the ordinary loss path, never "waiting for the host". A client whose link to
  the original is lost with nothing to take over ends after
  `SESSION_LOST_AFTER_MS`; under the successor a lost link or the successor's
  own "session lost" ends with "The new host stopped responding, so the game
  has ended." The promoted phone's player pressing Leave closes the room as a
  native host does (`LiveSuccessor::shutdown`), and a survivor whose link
  closes with the host's leave (`ClientPlayerRoute::host_left`) ends with
  `HOST_LEFT`, told as `SessionEvent::HostLeft` (the host-left notice). Any
  other ended session is told to the screens once as
  `SessionEvent::Disconnected(reason)`, so the existing notice shows it. When
  the armed room refuses the phone host's own seat (`attach_own`), the host's
  `Armed { unprotected }` lists that seat with the reason.
- **Re-dial failure.** The fresh session from `take_client` replaces the
  lobby session; the app confirms its `ConfirmHost` itself (only for the same
  host key) and it is seated natively, `Unprotected` ("Rejoining the lobby
  unarmed"). Its link is the switch's own, so it has no arming coordinator
  and cannot arm again in this session.
- **Bluetooth.** `choose_backup` locks the room's Bluetooth door
  (`HostLink::lock_bluetooth`) once the coordinator accepted the attempt (it
  refuses while any Bluetooth player or joiner is present): an open door
  closes, and `start_bluetooth` (and `Online::start_bluetooth_host`) refuse
  with "Bluetooth stays off while the room has a backup." until the room is
  unarmed again (a refused, failed or cancelled attempt unlocks it).
- **The standby's player leaving.** Its route's link closes, so its seat
  parks and departs after 30 s like any human's; the role stays and keeps the
  standby running. When the screen drops the match, `Drop` moves it to the
  install's `BackgroundSlot` (`Online::tick` pumps it) until the room ends:
  the standby stops, or after a takeover no other human remains. A seat
  still a member at C is driven as the `OwnSeat`; one that departed takes
  over seatless.
- **Tests** (`armed.rs`, real QUIC loopback, three `OnlineMatch` phones):
  an app host, standby and client arm, play a match (bots drive every seat),
  the host is killed (never advanced, nothing closed), both survivors resume
  on the same code (about 510 ms), the promoted phone hosts with its seat and
  the host's player departed, then a second failure ends the client with the
  documented reason, told once; the Bluetooth door refuses to open while
  armed. The standby's player leaves: the match moves to the background slot,
  its seat departs after 30 s (30 034 ms), the room stays armed, and a
  seatless takeover resumes the client (about 520 ms). A latched standby is
  dropped and its phone ends on the ordinary path when the host leaves while
  the original shows backup lost (latched). A silent standby pauses the room
  softly (unlatched). A declined backup leaves the room unarmed and the door
  unlocked. A refused pin falls back: the client rejoins the unarmed lobby
  and is never asked again. A host frozen 12 s longer on its session clock
  (a test time seam; the coordinators' windows do not see it) arms without
  pausing, resumes at the held game time, and its first armed commit sends
  the heartbeat epoch that fell due during the freeze (on game time, or with
  the old 5 s bound, it fails: the bound paused the room and the standby took
  over). Address-joined phones arm, the backup takes the offered code and
  both survivors resume on it after the host is killed. The promoted phone's
  Leave ends the survivor with host left. A refused own seat is listed
  unprotected. The deferred-command queue coalesces, drops stale taps and
  stays bounded. Reasons and states map as above.
- **For 7b.** The backup picker (`choose_backup`), the consent prompt
  (`ConsentRequested` → `answer_consent`), the arming/armed/paused/recovering
  presentation from `migration_state()` (and the host's unprotected list), a
  cancel control, and showing the room code on a promoted joiner (it has no
  `HostLink`).
- **Known gaps.**
  - A survivor's link that drops after `Resume` is not reconnected
    (`ClientPlayerRoute::reconnect` has no app caller): the session ends.
  - Commands issued while the role is between clients (a frame that froze)
    run on the next live frame; a `place_bumper` tap reads `false` in an
    armed room. The queue is bounded (`MAX_DEFERRED_COMMANDS`, 32, oldest
    dropped) and screens say how a command waits
    (`OnlineMatch::client_command_as`): an idempotent setting (`Latest`: the
    grip set every frame, the handicap, an unready on backgrounding) keeps
    only its newest value, and a tap (`Tap`: a bumper, a ready toggle, a
    ghost target) is dropped once it waited over `STALE_TAP_MS` (250 ms of
    session time) while the route was frozen or latched. Session time is held
    across the arming freeze, so a tap made then is not stale at the switch.
  - The standby phone's player who leaves while the original then dies
    within 30 s keeps a seat under the successor (Twang has no leave intent;
    the successor cannot depart its own seat). Nobody plays it. Its last
    frame is no correction point, so it is rebased to C with no clock
    correction, as is a seat whose own link dropped while the room played on.
    A seat whose last frame is stale with neither (a stall or suspension
    across the original's death) falls back to the same rebase when Fray
    refuses its correction.
  - A seat rebased with no correction that is then played (the link-drop
    case: its player keeps it under the successor) keeps a field clock up
    to its lag behind C. The host retires late hole sinks (300 ms
    tolerance), and nothing resyncs the field until the match ends.
  - The successor's own seat reports its session events through
    `OwnFrame::events` (see Own-seat frames). A failed own frame keeps its
    committed steps' events for the next one, so behind an inbox head that
    keeps failing for good they never surface, and the failed frame's counters
    (`applied`, `views`, `newest_receipt`, `intents`) are dropped; the app
    reads only the events.
  - Nothing runs while the app itself is in the background (no frames): a
    backgrounded standby pauses the room as backup lost.
  - **Wi-Fi port, still open** (the pace hold, the lead bound and the own-seat
    cut above):
    - The lead bound runs before a client frame's own clock work, so a sync
      round that completes inside the cut frame escapes it. At a round trip
      over about 180 ms that frame's correction can pass 250 ms and Fray
      refuses it. Narrow: the next bounded frame repairs it, so it matters
      only when that frame is the last before the cut. Stampede has the same
      gap; it will be fixed in both games after landing.
    - The remote route drops a committed client transaction's events when
      `queue_view`, `queue_applied` or `flush` fails afterwards (the own
      seat keeps its events across a failed frame; the route does not). The
      app then takes the lost-route path without them.
    - The headless kill trial still cuts the own seat with `ready`, not
      `ready_at_host`.
    - Out of scope for the port: a remote survivor whose correction Fray
      refuses has no fallback and ends (the own seat falls back to the
      unplayed rebase); the standby's 200 ms watch can fire on a live link
      (a Fray constant); throughput is 50 ms of game time per round trip;
      clients freeze after 100 ms without progress.

## Subprocess kill trial (two-player phone host)

`tests/migration/subprocess_kill.rs` (in the `migration` target) is the
automated real-process kill for Twang. It covers the two-player phone-host
case. The eight-seat headless case is Stampede's.

- **Host process.** `twang-headless migration-host --data-dir D --standby
  PUBKEY_HEX [--seed S] [--seconds N]` (the other `twang-headless` commands
  and their defaults are unchanged). The code is in
  `src/bin/headless/migration_host.rs`. It hosts a LAN-only room on
  localhost QUIC with its own playing seat: a loopback client next to the
  room's listener, played by a `BotPlayer`, as a phone host plays. The beacon
  uses a free port. It waits for the standby device to sit down, arms the room
  with it over the room's messages (`HostArming`, then `HostSwitch`) and
  attaches its own seat (`HostSwitch::attach_own`). It starts the match in the
  first armed batch and then drives the armed original as the app's
  `drive_host_armed` does. Its synthetic identity is the runtime key under `D`
  (`Identity::load_or_create`) plus a Signet attestation the test writes to
  `D/attestation.json`. The binary does not link the Signet verifier, so the
  host admits only the pinned `--standby` key and its own (each must carry an
  attestation; any non-empty one is accepted). The standby device verifies
  the host's attestation with the real verifier. **Test harness only — not
  for real rooms.** Fidelity limit: the host side does not run the real
  Signet admission, while the standby verifies the host with the real
  verifier.
- **Barrier.** The host prints one JSON line per step on stdout, flushed:
  `ready` (address, LAN token, room code, host key), `armed` (session,
  members, every human protected, own seat attached, whether the LAN token
  rotated), then `playing` (20 armed commits in play with a ball on the field;
  seed, seats, start time, host slot and player). A fault prints `paused` with
  the longest frame gap and the maximum time each frame step took (own seat,
  pair link, listener and routes, own seat's outputs, stage, sleep).
- **Test process.** It runs the standby phone in process, with its driver
  loop on its own thread: `ClientArming`, `ClientSwitch`, its own seat's
  `ClientPlayerRoute` beside `LiveStandby`, then the takeover (`OwnSeat`,
  `SurvivorLinks`, the barrier and `Resume`) and the successor, as the app
  drives them. It waits for `playing`, the phone in play with its clock synced,
  and 20 more standby installs. Then it SIGKILLs the host and measures, on the
  monotonic clock, the time from the kill to the phone's own seat taking the
  successor's `Resume`. It checks the same room code (the resume host serves
  it and the root binds it), the same session (host, standby and successor)
  and the same match (seed, seats and start time unchanged, committed time
  past the kill point). It checks a stable seat (same slot before, at resume
  and at the end, and the successor's lobby is exactly that seat). It checks
  that the host's player departed (the only retired watermark at the takeover)
  and was eliminated (lives 0, not alive). That leaves one player, so the duel
  ends with the phone as the winner, and the match completes (results) under
  the successor in term 1, with zero ledger violations. Each trial has fresh
  identities in fresh temporary directories and a fresh host process.
- **Run it in release**, as phones run:
  `cargo test --release --locked -p twang-session --test migration sigkilled -- --ignored --nocapture`.
  Stampede's trial showed that the default test build's per-batch signing and
  hashing can stall the host's frames. A stall no longer latches the room on
  the 250 ms game/security skew budget: the pace hold caps game time and the
  room shows the soft behind pause. One past the standby's 200 ms watch still
  lets the standby take over early. The test is `#[ignore]`d. One trial takes
  about 5 s, and ten take about 51 s.
- Two release runs:
  `TWANG SUBPROCESS KILL trials=10 max_resume_ms=484 per_trial_ms=[477, 476, 480, 477, 477, 476, 476, 475, 470, 484] same_code=true same_session=true same_match=true stable_seats=true host_player_departed=true completed=10 sigkill=true invariants=ok`
  and
  `TWANG SUBPROCESS KILL trials=10 max_resume_ms=477 per_trial_ms=[475, 476, 475, 475, 476, 477, 473, 475, 476, 477] same_code=true same_session=true same_match=true stable_seats=true host_player_departed=true completed=10 sigkill=true invariants=ok`.
- Real phones on real Wi-Fi (two Android phones), each run with the host's app
  killed: a laptop host with a phone player and a phone backup (the takeover
  about 160 ms after the kill, cuts 93 ms and 107 ms, accepted), and a phone
  host with a bot and a phone backup, killed in the lobby, mid-play and on
  Results (the takeover about 0.3 s each time; play goes on). A rematch on the
  new host works, and no survivor is struck for presence after a takeover.
- Not covered here: a host that plays among more than two humans, and the
  eight-seat case (Stampede's trial covers that).
