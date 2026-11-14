# Contributing

Thanks for your interest in Twang Thang. This is a small, mostly one-person
project, so the process is light:

1. **Open an issue first** for anything beyond a small fix, so we can check it
   fits before you put time into a pull request. A typo, dead link or obvious
   bug can go straight to a pull request.
2. **Run the checks before you open a pull request:**
   `cargo test --workspace --locked`. The release publisher and the update
   logic are tested in nostr-release-kit, not here. CI does not run on pull
   requests yet, so nobody else will run it for you.
3. **Keep pull requests focused.** One change per pull request is easier to
   review and easier to revert.
4. **Follow the existing code style and patterns.** If you're not sure why
   something is done a particular way, ask in the issue.
5. By submitting a pull request, you agree that your contribution is licensed
   under this repository's [MIT licence](LICENSE).

## What we won't merge

Twang Thang is the first game on a kit for decentralised games that respect
privacy. A change that breaks one of the rules in [docs/KIT.md](docs/KIT.md)
will be declined, however well made. That includes publishing a link between a
persona and the game, and adding discovery ("does this npub play?").

Security problems go through [SECURITY.md](SECURITY.md), not a public issue.
