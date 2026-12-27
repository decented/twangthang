# Security Policy

## Reporting a vulnerability

Please **don't** open a public GitHub issue for a security problem.

Report it privately through this repository's
[private vulnerability reporting](../../security/advisories/new). We don't have
an email address for security reports, so please use that channel.

## Scope

This covers the Twang Thang app (Android and desktop Linux builds), its
session, hosting and host-migration code (`crates/twang-session`), the Nostr
update channel and the More games installer (`app/src/release.rs`,
`app/src/games.rs`, which configure nostr-release-kit), the release publisher
configuration in `tools/release`, and this repository's CI workflow.
Problems in nostr-release-kit itself are welcome in its repository.

Problems in the libraries the game builds on (Fray, signet-play,
friend-link-kit) are welcome here too, or in those repositories directly.

## What we especially want to hear about

In rough priority order:

1. Anything that breaks the privacy rules in [docs/KIT.md](docs/KIT.md): a
   path that publishes or leaks the link between a player's persona and the
   game or this install, or that lets a stranger discover who plays.
2. A way to pass off a seat as someone it isn't: showing a friend's
   attestation on a seat they don't occupy, forging an invite, or being
   admitted online without a valid attestation. (Over Bluetooth or the same
   Wi-Fi a player without one is let in on purpose, as a guest marked "not
   signed in"; getting in that way from anywhere else, or looking signed in
   when you are not, is a bug.)
3. A forged release or update: anything that gets the app to offer or install
   an APK that isn't signed by the pinned release key and certificate.
4. Code execution, or a crash, on another player's device from game traffic,
   a link or a relay event.

Lower-severity issues (denial of service, non-sensitive information
disclosure and so on) are still welcome, just not as urgent.

## Supported versions

Only the latest published release gets fixes. If you are on an older build,
please update before reporting, or say which version you tested.

## What to expect

This is a small, mostly one-person project, so reports are handled on a
best-effort basis. You can expect an acknowledgement within about 7 days. We
aim to disclose within 90 days of a confirmed report, or sooner once a fix has
shipped, whichever is later; we'll coordinate timing with you if there's a
reason to wait. There's no bug bounty. If you'd like credit, tell us the name
(or npub) to credit you under and we'll include it in the release notes.
