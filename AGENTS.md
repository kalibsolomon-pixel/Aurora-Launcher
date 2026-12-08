# Agent operating guide

Aurora Launcher is an independent product built on [Pandora Launcher](https://github.com/Moulberry/PandoraLauncher)
(MIT): native Rust with a GPUI frontend. The roadmap and owner decisions are in
`docs/aurora/FORK_PLAN.md`. The archived 2.x launcher is on the `legacy-2.x` branch.

## Repository authorship and attribution

- Work performed with assistant tools belongs to the repository owner. Never
  credit an AI system, model or vendor as author, co-author or contributor in
  commits, pull requests, release notes or metadata, and never add AI
  `Co-authored-by` or similar trailers.
- Before committing, check the effective Git author and committer and use the
  owner's repository identity.
- Keep Pandora's MIT copyright notice, the Apache notices in `third_party/`, and the
  inherited Pandora history intact.

## Maintaining the code

- Aurora is maintained independently (owner decision, 2026-12-07). Pandora is the
  base, not an upstream: changes are not merged from Pandora, and Pandora's code is
  Aurora's to change, rename and restructure.
- Product logic that is not tied to a Pandora subsystem (release discovery,
  verification, compatibility) belongs in `crates/aurora`.
- `third_party/gpui-component` is Aurora's own copy of gpui-component; change it
  there. Never edit `vendor/`: it is `cargo vendor` output and its files are
  checksum-locked.
- Format code you write or substantially rewrite with `rustfmt.toml`. Reformat an
  inherited file only as its own commit, never mixed with behavior changes.
- Add a dependency only when implemented behavior needs it.

## Identity

- Public name **Aurora Launcher**; Windows executable `aurora-launcher.exe`.
- Never ship Pandora's (or any other application's) Microsoft client ID,
  CurseForge API key, update signing key or update URL. Sign-in uses Aurora's
  public Microsoft application ID (`crates/auth/src/constants.rs`, overridable
  with `AURORA_MICROSOFT_CLIENT_ID`) and its `http://localhost` redirect at
  path `/`. Refresh tokens issued to another client ID are never used; importers
  bring in account names only.
- Other values come from compile-time variables (see the README). When one is
  missing the feature is disabled or fails clearly; it never falls back to
  Pandora's value.
- CurseForge stays disconnected and hidden in the UI until Aurora has its own
  API key. Keep the code so it can be re-enabled.
- Use Aurora's own data directory. Never read from or write to Pandora's data,
  the 2.x data except through the one-way importer, or the user's `.minecraft`.

## Aurora Client and Ephemera

- Discover the latest published stable Aurora Client
  (`kalibsolomon-pixel/Aurora-Client`) and Ephemera
  (`kalibsolomon-pixel/Ephemera`) releases from GitHub. Accept only the exact
  release JAR with GitHub's published SHA-256, verify the bytes before use, and
  check compatibility from the JAR's `fabric.mod.json`, never from a release title.
  Branch and CI artifacts are never update sources.
- Updates are explicit and transactional with rollback. When a verified Client
  update needs a newer Fabric Loader, upgrade the loader from official Fabric
  Meta. Aurora-managed mod files are recorded and kept separate from user mods;
  never delete or alter user mods, config or saves.
- Ephemera is optional per instance and enabled by default. Failing to fetch it
  never blocks instance creation.

## Security

- Passwords never enter the launcher; Microsoft sign-in uses the system browser.
  Never log or serialize tokens.
- Downloads are untrusted until an expected hash is verified. Remote file names
  and URLs never determine local paths.
- Spawn processes with structured argument APIs, never shell strings.
- Check path containment before any destructive filesystem operation.

## Repository integrity

- Uncommitted changes and untracked files are user property; never delete,
  clean or reformat them. Never run `git clean` or broad recursive cleanup.
- Before committing, inspect the name-status diff and make sure no build, game
  or runtime data is staged. Never push unless the owner asks.

## Commands

```sh
cargo run
cargo build --release
cargo test --workspace
rustfmt --check <new Aurora files>
```

## Describing changes for users

Every pull request description and every set of release notes opens with a
`## What's new` section. The Discord update feed (`.github/workflows/discord-release.yml`)
posts it word for word, so write it for people who use Aurora Launcher, most of whom are not programmers:

- 1-5 short bullets in plain English: what changed for them and why it matters, e.g.
  "Resource packs can now be reordered by dragging."
- Name features as they appear to users. No file, class or function names, commit hashes,
  PR numbers, checksums, CI or build details.
- Fold internal work into one bullet ("Behind-the-scenes fixes and cleanup."). If nothing
  changes for users, write only `No user-facing changes.` and the PR is not announced.
- Technical detail, verification and rationale go in the sections after it.

A change pushed without a PR carries the same bullets in its commit message, under a plain
`What's new:` line (Git drops lines that start with `#`). Releases without their own section
are announced from the PR and commit sections since the previous release.
