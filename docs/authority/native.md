# Dedicated authority adapter

`twang-session` retains native networking, clients, bots and migration by
default. `--no-default-features --features authority` selects the keyless
`host::authority::TwangAuthority` and the existing pure game rules. It uses
Fray's unchanged `Authority` trait. The peer-hosted native API remains separate.

The trusted shell verifies transport identity and the existing persona
admission policy before supplying `Joined`. `PeerInfo` contains public path,
RTT, attestation and inbox-relay data; the runtime key is `Player.identity`.
A remote payload cannot choose its player ID, join metadata or a `Control`.
The connection mapping allows 16 links: eight remote links and eight local
bot clients. This lets a human replace a bot in the full eight-seat lobby
while the displaced bot awaits its ordered departure. Bot connections carry no persona. The dedicated host has no player seat.
The adapter verifies the existing end-to-end presence proofs; it owns no
private key, verifier callback or signing callback. Its host public key
identifies epochs. Native peer-hosted signing still uses the existing API.

Each step starts with `Control::SecurityTime`, supplied from the trusted
shell's monotonic clock, followed by ordered events and one `tick`. Simulation
uses the configured integer tick rate; security time continues across a
simulation pause. Missing, repeated or regressing samples fault the session.
An activation fence in that control is supplied only after the existing
migration shell has verified it; the adapter retains the existing frozen
security-revalidation transition and does not authenticate a fence itself.

Checkpoints contain the unchanged native game image inside a versioned
adapter envelope. The envelope binds config, explicit seed, completed tick,
logical-player mapping, public peer facts and pending joins. Pending joins
matter here because the native migration image deliberately excludes them.
The native checkpoint schema, hashing domain and callback-restoration checks
remain unchanged. Fray authority hashing uses its distinct authority domain.
No transport handle or callback is encoded.

Bot field/client state and queued bot-link traffic remain shell recovery
state, captured by the existing complete runner codec. Restoring an adapter
alone does not restore those clients or authenticate a connection. The shell
must bind its full recovery state separately and retain existing migration
fencing. Full checkpoints go only to designated consenting trusted backups.

Commands are captured and bounded before return, with cumulative per-step
limits of 256 commands and 256 KiB, and 1 KiB per game message. The runner
must validate each whole returned batch before applying it. Authority errors
latch; outputs from a failed call are discarded, with no rollback promise.
These native checks do not implement a process sandbox or qualify a release.
