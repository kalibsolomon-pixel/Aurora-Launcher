# Aurora Launcher

Aurora Launcher is a Minecraft launcher for [Aurora Client](https://github.com/kalibsolomon-pixel/Aurora-Client)
and [Ephemera](https://github.com/kalibsolomon-pixel/Ephemera). It is built on
[Pandora Launcher](https://github.com/Moulberry/PandoraLauncher) by Moulberry and maintained independently.

Work in progress. See [docs/aurora/FORK_PLAN.md](docs/aurora/FORK_PLAN.md) for the roadmap.

## Features
- (Optional) sandboxing, to prevent mods from harming your system
- Cross-instance file syncing (options, saves, etc.) (https://youtu.be/wb5EY2VsMKg)
- Mod deduplication when installed through launcher (using reflinks or hard links)
- Secure account credential management using platform keyrings
- Uncapped live game log output
- Content browser providing mods from Modrinth (CurseForge is currently disabled)
- Unique approach to modpack management (https://youtu.be/cdRVqd7b2BQ)
- Native application (no Electron/Tauri)
- No third-party metadata servers (no downtime, no delay when MC updates)
- Automatic redaction of sensitive information (i.e. access tokens) in logs

## Updates

At startup, official builds check for a signed launcher release and restart after installing it.
Aurora also checks existing Fabric instances for compatible Aurora Client and Ephemera releases.
It waits for games to finish, keeps disabled mods disabled and skips conflicting mods and files
it cannot verify. Missing Ephemera stays uninstalled.

If you start using the launcher before the download finishes, choose **Restart to update**
when you're ready. Aurora restores the previous launcher if the replacement fails to open.
A deferred download is checked again before the next launch, including game shortcuts.
Interrupted downloads retry on the next startup. Aurora skips releases that fail to start
until a newer version arrives. For a read-only installation, download the appropriate
[installer or Debian package](https://github.com/kalibsolomon-pixel/Aurora-Launcher/releases/latest).

Each instance keeps up to ten manual restore points and ten automatic restore points separately.

Turn on **Settings → General → Manage updates manually** to choose when to install updates.
This shows **Update Center**, the launcher update check and per-instance rollback controls.
Rolling back skips that version for that instance even if you switch back to automatic updates.
Open **What's new** beside Settings to read recent release notes in either mode.

## Playing on a busy PC or connection

Open **Settings → Gameplay** and choose **Apply preset**. Aurora turns on Competitive mode,
reduces background work and holds new content downloads until your game closes.
Choose a speed to keep downloads moving, or use **This session** for a temporary change.

Before joining, click a saved server’s ping to check response times. On Windows, **Check activity**
shows CPU, available RAM and network traffic. See the [gameplay guide](docs/aurora/GAMEPLAY.md)
for per-instance Java tuning, app CPU checks and bandwidth settings.

## Building

```sh
cargo run
cargo build --release
```

Release builds read these optional compile-time variables:

| Variable | Purpose |
| --- | --- |
| `AURORA_MICROSOFT_CLIENT_ID` | Overrides Aurora's Microsoft application ID |
| `AURORA_CURSEFORGE_API_KEY` | Enables CurseForge; without it CurseForge is never contacted and is hidden |
| `PANDORA_RELEASE_VERSION`, `PANDORA_UPDATE_PUBKEY`, `GITHUB_REPOSITORY_URL` | Enable the signed self-updater |
| `DISCORD_INVITE` | Shows the Discord button |
| `AURORA_BUG_REPORT_URL` | Repository the Report a bug dialog files issues in (default: Aurora's private tracker, `kalibsolomon-pixel/Aurora-Launcher-Bugs`) |

## License

MIT. Aurora Launcher keeps Pandora Launcher's copyright notice; see [LICENSE](LICENSE).
`third_party/gpui-component` is Apache-2.0; see its README.
