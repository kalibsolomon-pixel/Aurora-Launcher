# Aurora Launcher on Pandora — fork plan

Owner decision (2026-12-06): Aurora Launcher restarts as a fork of
[Pandora Launcher](https://github.com/Moulberry/PandoraLauncher) (MIT). Pandora
supplies the general launcher (instances, loaders, content browser, sandboxing,
sync, accounts, Java). Aurora adds managed Aurora Client and Ephemera bundling
and updates, then revamps the UI.

## Repository layout

- `main` stays on Aurora 2.x until `next` is ready to replace it.
- `legacy-2.x` archives the final 2.x code and carries the bridge release.
- `next` is built on Pandora's history. Aurora is maintained as an independent
  product from here (owner decision, 2026-12-07): Pandora is the base, nothing is
  merged from it, and the `upstream` remote has been removed.
- Product logic not tied to a Pandora subsystem lives in `crates/aurora`;
  Pandora's crates are changed freely where Aurora needs it.
- `third_party/gpui-component` is Aurora's own copy of the UI component library.

## Decisions

| Topic | Decision |
| --- | --- |
| Repository | Replace in `kalibsolomon-pixel/Aurora-Launcher` (not a GitHub fork) |
| Existing 2.8.x users | Bridge release: final 2.x update hands off to the new launcher; new launcher imports 2.x instances once; accounts sign in again |
| Pandora features kept | Modrinth browser, CurseForge (code kept, disconnected and hidden until Aurora has its own API key), sandboxing, cross-instance sync, vanilla and all loaders |

## Phases

### 0. Fork setup (done)

`legacy-2.x` branch, `next` branch, this plan, `AGENTS.md`. (The `upstream` remote
used at the start was removed when Aurora became independent.)

### 1. Identity and ownership

Replace everything that belongs to Moulberry before any public build:

- Microsoft client ID: Aurora's own public registration (the same ID 2.x uses),
  overridable with `AURORA_MICROSOFT_CLIENT_ID`. Redirect is `http://localhost`
  at path `/`. Never Pandora's client ID; the MultiMC/Prism importer no longer
  copies tokens issued to those launchers.
- CurseForge: remove Pandora's API key. Read an optional compile-time key; with
  none, CurseForge requests are disabled and the CurseForge source is hidden in
  the UI.
- Self-update: point the existing signed-manifest updater at Aurora's releases
  with Aurora's signing key (Pandora already gates it on compile-time variables).
- User agent, data directory (`AuroraLauncher`, separate from both Pandora and
  the 2.x `com.aurora.launcher.native-preview` data), single-instance socket,
  executable and package metadata (`aurora-launcher.exe`, `Aurora Launcher`),
  icons, Discord and documentation links.
- Keep Pandora's MIT copyright notice and add Aurora's alongside it.

Done on `next`: client ID and redirect, CurseForge gate and hidden UI, MultiMC
token import removed, data directory, socket, credential namespaces (application
ID `com.aurora.AuroraLauncher`), user agent, window identity, launcher name and
sandbox name, locale text, Discord fallback removed, executable `aurora-launcher`
with Windows version metadata, Windows and Linux icons, build scripts and update
URLs from `GITHUB_REPOSITORY_URL`, README and LICENSE.

Left for later phases:

- macOS icon (`package/mac.icns`), the icon SVG sources and the in-app logo
  (`assets/icons/pandora.svg`): UI revamp.
- Flatpak metadata (`package/flatpak`) and CI (`.github/workflows`, branch and
  signing secrets): release phase.
- Internal names (`Pandora*` types, the `pandora_launcher` crate directory, the
  `.pandora.` instance metadata prefix and the Java `LaunchWrapper` class) can now
  be renamed whenever convenient; the `.pandora.` prefix needs a migration because
  it is stored in instance folders.

### 2. Aurora Client and Ephemera

New `crates/aurora`, ported from 2.x `core/src/updates/client.rs`,
`core/src/distribution/{github,ephemera}.rs` and `core/src/aurora`:

- Discover the latest published stable Aurora Client and Ephemera releases from
  their GitHub repositories. Accept only the exact release JAR with GitHub's
  SHA-256, verify before use, then check `fabric.mod.json` compatibility
  (Minecraft, Java, Fabric Loader, Fabric API).
- The "Aurora" instance preset includes Fabric, Aurora Client and Fabric API.
  It adds In-Game Account Switcher when a compatible Fabric build is available.
  Ephemera is optional per instance and on by default.
- Explicit, transactional updates with rollback. Raise Fabric Loader when a
  verified Client update needs it. Aurora-managed mod files stay distinguishable
  from user mods; never touch user mods or config.
- Hook into Pandora's existing content install and deduplication paths rather
  than a parallel installer.

Done on `next`:

- `crates/aurora`: GitHub release parsing, a SHA-256-addressed JAR cache that
  re-hashes on every reuse, `fabric.mod.json` and mixin inspection, the Fabric
  predicate matcher from 2.x, and newest-compatible selection. Malformed releases
  are skipped and logged instead of failing discovery.
- The create-instance dialog offers Aurora first and by default. The Client is
  verified before the instance exists. Ephemera is best-effort. Fabric API and
  In-Game Account Switcher come from Modrinth for the selected Minecraft version,
  and Fabric Loader follows Pandora's latest-stable default.
- "Check for updates" recognizes installed `aurora` and `ephemera` mods by mod id
  (stray copies included) and offers verified GitHub releases. Applying one
  re-verifies the JAR, raises a pinned Fabric Loader the update needs, and
  replaces the old file only after the new one is copied, keeping its disabled
  state. User mods and config are never touched.

Not yet done:

- Limiting the Minecraft version list to versions with an Aurora release.

### 3. Migration and bridge release

- Importer for 2.x instances, built on Pandora's `launcher_import` framework.
  Copies user content; never moves or deletes 2.x data.
- Final 2.x release on `legacy-2.x` that announces and downloads the new launcher.

Done on `next`: "Import from Aurora Launcher 2.x" reads
`<local data>/com.aurora.launcher.native-preview` (registry schemas 4 to 6),
copies each instance root into `.minecraft` without `game/`, 2.x install state,
locks, logs, crash reports or the In-Game Account Switcher's credential file, and
maps version, loader, pinned loader, memory, JVM arguments, custom Java, icon and
playtime. Accounts come across by name only. On first start the launcher opens
the Import page with 2.x data detected, once.

Bridge (owner decision, 2026-12-07): a normal signed 2.9 update through the
existing `native-preview` updater shows an "Aurora Launcher 3 is here" screen
and, when the user agrees, downloads, verifies and runs the new launcher's
installer. 2.x stays installed and its data is left in place for the importer.
Built after the UI revamp, because it must point at a published 3.0 release.

### 4. UI revamp

Owner decision (2026-12-07): concept C2, specified in `UI_DESIGN.md`.

Done on `next`: design tokens and themes, gem-facet bevels in Aurora's
gpui-component (buttons, inputs, number inputs, selects, switches, checkboxes,
menus, popovers, tooltips, dialogs, notifications, group boxes, sidebar menus,
scrollbars), library input and button padding aligned to the 4 px token grid,
the Aurora ribbon logo artwork (sidebar mark and Windows/packaging icons),
the window frame bevel, the sidebar, the instance page (header with Aurora and Ephemera
chips, tabs in mockup order, Overview with the Playtime chart and Quick play
card, Worlds, Mods, a full-width tab bar), a Home dashboard in place of
Pandora's Quickplay page, framed artwork, Material Symbols instance icons (with
the 2.x icons imported), sync groups (Pandora's syncing migrated to an "All
instances" group; folders merge when shared and leave a copy when unshared),
the
Settings window, Customization, content rows, the Instances
grid, Discover, Skins, Import, Syncing and the Quickplay page. Primary actions
use the theme color. Per-day playtime history is recorded, and the 2.x importer
carries 2.x's daily history over.

### 4b. Bringing back 2.x features

Owner decisions (2026-12-07), from a review of what 2.x had that the new build
lacks. Work proceeds roughly in this order:

1. Shell: content centred, larger and more comfortable, better use of icons,
   especially in the sidebar.
2. Performance modes (Efficient, Balanced, Performance: low-latency GC
   presets, memory advice from the machine, Windows EcoQoS opt-out). Ephemera's
   smooth gameplay depends partly on what the launcher sets. Per-instance window
   resolution and fullscreen. (Done.)
3. Ephemera renderer conflict handling (Sodium, Iris, VulkanMod, Nvidium), and
   adding Aurora Client or Ephemera to an existing Fabric instance. (Done.)
4. Play readiness: why Play won't work and the fix, shown as the launcher's
   fading notifications. (Done.)
5. Crash cause detection and Mod Bisect. (Done.)
6. Aurora Client update safety: a review before applying, the previous JAR kept
   for rollback, and old JAR cleanup. (Done.)
7. World backups and restore. (Done.)
8. Playtime ranges (7 days, 30 days, all time) and favourite servers. (Done.)
9. Instances page search, tags, pinning and `.mrpack` drag and drop; a
   screenshots gallery and game log extras (severity filter, follow tail, crash
   labels, crash folder); skin favourites, rename and preview controls; a full
   HSV accent picker, a manual launcher update check and launcher shortcuts.
   (Done.)
10. Storage manager and install recovery. (Done.)
11. Discord Rich Presence, reimplemented from scratch. (Done.)

Done so far:

- Shell: the page column is centred with a maximum width, sizes follow the font
  size, and the sidebar uses Material Symbols.
- Performance modes: `crates/aurora/src/performance.rs` carries 2.x's collector
  preset and memory advice with their thresholds. Performance mode adds
  Generational ZGC (Java 21 and newer, at least 6 GiB of machine memory and a
  4 GiB heap) or a tuned G1 (Java 17 and newer). It pins and pre-touches the
  configured heap only when at least 2 GiB of available memory would remain.
  Explicit JVM heap sizes, pre-touch settings, a soft heap limit or an
  explicit request to return unused ZGC memory disable automatic pinning.
  A soft limit leaves the configured hard maximum in place. A custom
  initial RAM percentage or fraction takes precedence over the saved minimum.
  The last explicit maximum in bytes takes priority over a RAM percentage
  or fraction. With only a relative maximum, Java sets both heap sizes.
  Performance mode estimates that maximum from the RAM budget (`MaxRAM`
  or system memory) to choose the collector. In every mode
  a custom maximum replaces the saved maximum and hides the suggestion.
  A saved minimum is omitted when it exceeds the custom maximum or the JVM
  flags already specify an initial or minimum heap size. An explicit
  collector takes precedence. On Windows the launcher also opts the game
  out of power throttling. The Java version is asked of the
  binary actually launched, so custom Java is covered. Balanced picks the same
  collector, without pinning the heap, when Ephemera is enabled and Aurora
  supplies Java. Ephemera on/off comparisons use it on both sides. Otherwise
  Efficient and Balanced change nothing at launch; every mode sets what the memory suggestion aims
  for (1.5, 2 and 4 GiB), applied only with "Use suggestion". 2.x's Custom
  mode becomes Balanced on import, its JVM arguments carried as flags.
- Game window: width and height (100 to 7680, both needed) feed Mojang's
  custom resolution arguments, and fullscreen adds `--fullscreen`. The 2.x
  importer carries the mode, window size and fullscreen across.
- Ephemera conflicts and adding Aurora/Ephemera: `crates/aurora/src/conflicts.rs`
  and `jar::inspect_installed` inspect installed Fabric mods (including
  `provides`, `breaks` and nested Jar-in-Jar entries) for Ephemera's conflicting
  renderers (`sodium`, `iris`, `vulkanmod`, `nvidium`), Aurora Client's `breaks`
  list (in both directions) and duplicate copies. Existing Fabric instances can
  add Aurora Client or Ephemera from Instance Settings or the Mods tab's Add
  menu; the release JAR is SHA-256 verified before any existing mod is touched,
  Fabric API is added when missing, pinned Fabric Loader is raised if needed,
  and conflicts prompt to safely rename conflicting JARs to `.disabled` (with an
  option to keep renderer mods enabled for Ephemera). Installing a conflicting
  renderer mod into an instance with Ephemera automatically disables Ephemera to
  `.disabled` and notifies the user; toggling a conflicting mod on warns
  immediately, and Mods and Settings show inline conflict banners with one-click
  disable actions.
- Play readiness: `crates/aurora/src/readiness.rs` and
  `crates/backend/src/readiness.rs` check account selection, custom Java
  existence, memory bounds, quick-play targets/version support and active
  Ephemera/Aurora mod conflicts before launch. Blockers and quick-play
  advisories appear as the launcher's animated fading notifications with
  one-click fix actions (Sign in, Choose account, Review mods, Open settings,
  Open worlds). When Microsoft sign-in fails during launch, the launcher offers
  an explicit Play offline button on a fading notification instead of silently
  falling back to offline mode.
- Crash cause detection and Mod Bisect: `crates/aurora/src/crash.rs` and
  `crates/backend/src/crash_bisect.rs` classify Minecraft crashes locally from
  bounded tails of `latest.log`, archived `.log.gz` files, and newest
  `crash-*.txt` reports (Java compatibility, Fabric/Forge dependency errors,
  mod config conflicts, corrupt configs, Mixin failures, OutOfMemoryError,
  GPU drivers, native crashes, disk full) and extract implicated mod IDs.
  Unexpected non-zero game exits show a fading crash notification with a
  one-click fix action; the Logs tab shows an inline Crash Diagnosis card with
  a manual "Diagnose crash" button and direct crash-report open. `crates/aurora/src/bisect.rs`
  persists schema-1 Mod Bisect sessions in `<instance_root>/.mod-bisect.json`,
  protects core mods (`aurora`, `fabric-api`, `fabric`), safely renames only
  validated `.jar` / `.jar.disabled` files, and is driven from a guided panel
  on the Mods tab (Play, It crashed, It worked, Undo, Keep disabled / Restore all).
- Aurora Client update safety: clicking Update on Aurora Client or Ephemera (or
  running "Update all") opens a Review dialog showing the version change, file
  size, verified SHA-256, GitHub release notes, any pinned Fabric Loader change,
  mod conflicts, and a rollback notice before anything is written. Applying an
  update hashes and saves the previous JAR in `<instance_root>/.aurora-rollback/`
  (`crates/aurora/src/rollback.rs`, schema 1), swaps the file first, and only
  raises a pinned Fabric Loader after the new JAR is safely installed. Mods and
  Instance Settings show a one-click rollback strip (which re-verifies the saved
  backup's SHA-256 and restores the previous JAR and loader pin) plus a Discard
  backup action. `JarCache::prune` (`crates/aurora/src/download.rs`) runs after
  Aurora installs and updates to remove stale `.part` files and old unreferenced
  cached JARs from `aurora/jars/` while keeping anything referenced by pending
  updates or rollback backups.
- World backups and restore: `crates/aurora/src/world_backups.rs` and
  `crates/backend/src/world_backups.rs` create compressed local ZIP backups of
  singleplayer worlds under `<instance_root>/.world-backups/<world_dir>/`
  (skipping `session.lock`, rejecting symlinks/reparse points and path
  traversal, enforcing a 50,000-file / 4 GiB cap, and refusing create/restore
  while Minecraft is running). Restores automatically snapshot a `pre_restore`
  backup of the current world first, extract into private staging, swap
  atomically, roll back on failure, and reload the instance's worlds list. Each
  world row on the Worlds tab has a Backups button opening the World Backups
  modal (`crates/frontend/src/modals/world_backups.rs`) with optional labels,
  inline restore/delete confirmations, and fading status notifications.
- Playtime ranges and favourite servers: `InstancePlaytime` carries 7-day,
  30-day, and 12-month UTC buckets from `playtime_history.rs`, combined across
  all instances on Home and per instance on Overview. The Playtime card has a
  persisted `7d | 30d | All` switcher (`InterfaceConfig::playtime_range`) with
  corresponding daily/monthly bar charts and hover tooltips. Server rows carry a
  star toggle persisted in `InterfaceConfig::favourite_servers` by normalized
  server address; favourites float to the top on Home, Overview, and Worlds, and
  the Worlds tab's Servers card includes a one-click Favourites filter.
- Instances, screenshots, logs, skins and settings extras:
  - Instances page (`pages/instances_page.rs`, `component/instance_list.rs`):
    live search bar (name, version, loader, group, tags), persisted pinning and
    user-defined tags (`InterfaceConfig`), filter strip (`All | Pinned | <tags>`),
    and `.mrpack` / `.zip` drag-and-drop to create instances directly.
  - Screenshots gallery (`pages/instance/screenshots_subpage.rs`) on its own
    instance tab with newest-first thumbnail grid, full-size preview dialog,
    open image/folder, copy path, and confirmed delete.
  - Game log extras: live `GameOutputRoot` adds `All | Info+ | Warn+ | Error+`
    severity filters and a Follow tail toggle; `GetLogFiles` and `logs_subpage.rs`
    include `crash-*.txt` files labelled `[Crash]` plus a Crash folder button.
  - Skins page (`pages/skins_page.rs`, `component/player_model_widget.rs`):
    persisted favourites + Favourites filter, custom skin names with rename
    dialog, and quick 3D preview controls (Front, Back, Spin, Walk, Zoom -/+,
    Reset).
  - Settings (`settings/appearance.rs`, `settings/general.rs`, `backend/update.rs`,
    `backend/shortcut.rs`): full HSV accent picker (Hue/Saturation/Brightness
    sliders synced with `#RRGGBB` and presets), manual launcher update check, and
    Desktop / Start Menu Aurora Launcher shortcuts.
- Storage manager and install recovery: `crates/backend/src/storage.rs` inspects
  launcher disk usage across instances, shared game files, managed Java
  runtimes, metadata cache, Aurora JAR cache, and temporary files without
  following symlinks or touching user data. Settings → Storage
  (`crates/frontend/src/settings/storage.rs`) shows the full breakdown and lets
  users clean temporary files, clear metadata cache, prune unreferenced Aurora
  JAR cache objects, and remove managed Java runtimes while all instances are
  stopped. Instance Settings → Install recovery
  (`crates/frontend/src/pages/instance/settings_subpage.rs`) adds a read-only
  health check (corrupt/truncated mod JARs, stale recovery temp files, custom
  Java, bisect/rollback manifests) and a one-click cache & metadata repair that
  cleans stale staging files, resets metadata, and removes only SHA-1-mismatched
  asset objects and corrupt library JARs so the next Play re-verifies cleanly.
- Discord Rich Presence: `crates/backend/src/discord_rpc.rs` implements local
  Discord desktop IPC v1 from scratch (Windows named pipes `discord-ipc-0..9`
  with `PeekNamedPipe` timeouts, Unix domain sockets across XDG/Flatpak/Snap
  paths, strict 64 KiB frame bounds, and a lazily spawned background worker
  that clears presence cleanly on disable or quit). Persisted in
  `BackendConfig::discord_rpc` (`enabled: false` by default) and configured in
  Settings → General under Discord Rich Presence with granular privacy toggles
  (instance name, Minecraft version, mod loader, elapsed play time). Never
  transmits accounts, tokens, file paths, launch arguments, or server
  addresses.

Not carried over: account session status, mod update pinning, modpack merge
review, content origin labels, a downloads queue, the Borealis background, a
command palette, a tray icon, the media widget, and Pulsar (for now).

### 5. Release

Signed builds and installers per `RELEASING`, update manifests, then `next`
replaces `main`.
