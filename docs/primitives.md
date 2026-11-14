# Shared primitives: pinned revisions

Twang Thang takes its shared crates as git dependencies, pinned by full
revision. No sibling checkout is needed for the Rust build (the APK build also
compiles the Java of nostr-release-kit, so `tools/build-apk.sh` needs a checkout of it).

| Repository | Crates used | Revision |
|---|---|---|
| https://github.com/forgesworn/fray | `fray-net`, `fray-relays`, `fray-keep`, `fray-session` | `1350014f3c95f5c48cb6290f4f9cddc97fa318c6` |
| https://github.com/forgesworn/signet-play | `decented-signet` | `7594a05450e3224aa8fc464a6fd69f36a642d52f` |
| https://github.com/forgesworn/friend-link-kit | `decented-invite` | `91e9e2a53713805a8d50e59b3746815dbb0045d6` |
| https://github.com/forgesworn/nostr-release-kit | `nostr-release-kit` | `1c16b3e49433e635263b73e0efd600e8fbe647b3` |

signet-play itself depends on `fray-relays` from Fray 4943413 and on
friend-link-kit at the revision above. It also brings in
`fray-relay-client` (https://github.com/forgesworn/fray-relay-client),
`signet-nip46-client` (https://github.com/forgesworn/signet-nip46-client) and
`signet-contacts` (https://github.com/forgesworn/signet-contacts-rs) at the
revisions it pins. Twang Thang does not depend on those three directly;
`Cargo.lock` records them.

## The one rule

Every Fray crate in a build must come from the same git URL and the same
revision as the one signet-play uses. To Cargo, `fray-relays` from a path and
`fray-relays` from git are two different crates, and so are two revisions of
the same git URL: the build would carry two copies and their types would not
match. A project that uses signet-play must therefore take all its Fray crates
from `https://github.com/forgesworn/fray` at the revision signet-play pins,
and move them together when that revision changes.

**Current exception.** Twang Thang needs Fray 1350014 (the opt-in Bluetooth
door key), while signet-play 7594a05 and `fray-relay-client` 7b22430 still pin
Fray 4943413. So `Cargo.lock` carries `fray-relays` at both revisions. The two
copies are the same code, because the door-key change did not touch that
crate, and no `fray-relays` type passes between signet-play and the rest of
the build, so it compiles and behaves as one. It ends when those two repos
move to Fray 1350014 or later.
