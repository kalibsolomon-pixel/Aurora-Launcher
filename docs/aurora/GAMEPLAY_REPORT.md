# Aurora Launcher competitive play report

13 December 2026 · Windows development build

## Summary

Aurora can now reduce its CPU, disk and network activity while Minecraft is running. The
largest measured improvement was in background file verification. In two local runs the
launcher averaged **3.46% of total CPU capacity** with reduced activity, down from **10.84%**.
The same work took **5.67 seconds** instead of **1.96 seconds**. This gives the game more
room during background work at the cost of slower installs and file checks.

**Recommended starting point** — Finish required installs, open **Settings → Gameplay**
and choose **Apply preset**. This turns on Competitive mode, reduces launcher activity,
pauses background requests and sets content downloads to **After play**. The preset leaves
Quick Play scope, live game output and Windows priority preferences intact. **Undo preset**
restores the previous choices until the next manual Competitive mode edit or launcher restart.

Competitive mode starts off. No settings were enabled on the owner's PC or in the owner's
launcher profile. The [gameplay guide](GAMEPLAY.md) explains the controls and includes
commands to reproduce the benchmarks.

## What changed

### Match controls

- The new Gameplay page is searchable. **Ready** means Aurora is waiting for an eligible
  game. **Active** means the limits are in effect. Limits stay active until the last
  eligible game closes, including when several instances run together.
- **Only for multiplayer Quick Play** limits activation to launches directly into a server
  or Realm. Joining through the Minecraft menu cannot trigger this filter. Returning to
  that menu keeps the limits active until the game exits.
- Changes can take effect during an install or match. The launcher handles rapid edits,
  reports save failures and restores the saved value after a failed write. Turning the
  mode off keeps the individual choices for next time.

### CPU, disk and launcher windows

- **Reduce launcher activity** puts scans, imports, mod staging, verification, extraction
  and cache saves through a shared worker. Windows uses background scheduling for this
  work when available. Up to two new game files can be in progress so downloading and
  verification can overlap.
- Busy logs and progress views update at most five times per second. Background skin
  previews and loading animations pause. Routine housekeeping moves to 15-second
  intervals while game exit checks continue every second.
- **Skip live game output** avoids starting launcher log readers or buffering live output
  for the next eligible launch. Minecraft keeps its own logs. Leave this option off when
  troubleshooting.
- **Hide main window on launch** shares the existing Customization preference. Aurora can
  release the main window during play, reopen on demand and return after the last game
  closes. Closing a window no longer has to interrupt a pending launch or benchmark restore.
- **Give Minecraft more CPU priority** is optional and off by default. Aurora can move a
  directly launched Windows game from Normal to Above normal and undo its own change
  during play. It skips wrappers and respects priority changes made outside Aurora.

### Bandwidth management

- Content downloads now share one limit across mods, packs, Aurora Client, Ephemera,
  launcher updates, Java, libraries and game assets. Available choices are **After play**,
  **250 or 500 kbps**, **1, 2, 5 or 10 Mbps**, and **Unlimited**.
- **After play** holds new content requests before opening a connection. Already-open
  transfers share 250 kbps. Turning on Competitive mode manually uses 1 Mbps by default.
- **This session** can temporarily change the limit from Gameplay, the progress panel,
  release review or Update Center. This can unblock a second launch waiting for game
  files. The temporary choice expires on session end, disabling the mode or changing the
  saved speed. A stale menu cannot change the next session.
- Aurora paces downloads across concurrent transfers, updates the budget when a limit
  changes, and uses smaller HTTP/2 receive windows for capped transfers. Time spent
  deliberately waiting does not consume the normal transfer timeout. Buffering can
  still produce short bursts.
- **Pause background requests** stops automatic and manual saved-server pings in progress
  without caching a failure or partial comparison. Automatic checks resume against the
  current saved list. Interrupted artwork and automatic avatar downloads restart after
  play. Opening Skins still permits an explicit preview.
- Sign-in, shared metadata, Minecraft and other applications remain outside the content
  limit. Aurora does not reserve bandwidth on the router or change system routing.

### Server checks and Windows diagnostics

- Click a saved server's ping or **Retry ping** for three status requests. Aurora validates
  the echoed response and reports median, range and reply count. It supports bracketed
  IPv6 addresses with ports and avoids redundant service lookups for numeric addresses.
- Two complete checks within ten minutes can show the previous median for the same
  address and protocol. Windows can show Wi-Fi or Ethernet and average traffic between
  the first and last replies. The reading includes other apps using that adapter. Aurora
  omits uncertain readings, including when the source or adapter changes. The readings use
  [Windows interface counters](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getifentry2ex).
- **Check activity** takes a two-second local sample of total CPU, Aurora CPU, available
  memory, adapter traffic, Aurora downloads, errors and discards. **Check again** compares
  two samples side by side. **Clear results** removes them. There is no continuous polling.
- **Check app CPU** separately lists up to three busy executable names in the current
  Windows session. It groups processes by name, excludes Aurora and skips inaccessible
  processes and readings below 0.1%. App names stay in memory and disappear on a regular
  check or when results are cleared.
- Shortcuts open Task Manager, Game Mode, Captures, Startup apps, Network & internet and
  Delivery Optimization. The player decides which background apps or Windows settings
  to change. Aurora does not stop unrelated processes or change their priorities.

### Java and game performance

- **Use fewer Java workers** is an optional per-instance setting for Java 17 or newer
  with at least six available logical processors. It sizes Java's worker pools for about
  three quarters of the available processors. On the 28-processor test machine Java
  reported 21 processors, with parallel and concurrent GC workers changing from 20 and
  5 to 16 and 4. This setting can slow chunk loading.
- **Default vs fewer Java workers** in A/B Benchmark compares both choices on a compatible
  Fabric instance with frame reporting. It leaves the saved preference unchanged.
- Worker and collector tuning respect instance flags, launcher defaults, inherited Java
  settings and options files. The launcher checks the selected Java version and avoids
  applying conflicting automatic tuning. It does not open external options files to
  inspect them.
- Memory advice accounts for explicit maximums in `_JAVA_OPTIONS`. Aurora omits its
  generated minimum if it exceeds an inherited maximum or initial heap. Saved memory
  values and explicit user arguments stay intact. The check follows the
  [OpenJDK 25 option parser](https://github.com/openjdk/jdk25u/blob/master/src/hotspot/share/runtime/arguments.cpp). Conflicting user-specified arguments
  can still require manual correction.

### Install and recovery safeguards

- Queued scans retain pending paths across cancellation. Repeated cache writes are
  coalesced. Artwork lookups are deduplicated and oversized icon responses stop early.
- Downloads remain cancellable while queued or staging. Unfinished temporary downloads
  are cleaned up. Required files are prepared before creating new Aurora instances.
  The final write and benchmark restoration are protected from mid-operation cancellation.
- Modpack extraction reports copy errors and preserves the source archive after cancellation,
  failure or changes to the archive. The launcher keeps checking for game exits and
  accepting bandwidth changes during longer operations.
- Gameplay controls have searchable labels and keyboard-accessible selectors. Session speed
  menus fit short progress windows. The standalone gameplay guide covers the settings,
  test procedures and tradeoffs.

## Validation

### File verification

Windows, 28 logical processors. Each run hashed 8 GiB by repeatedly reading a warm
32 MiB working set. Percentages are launcher CPU time as a share of total machine capacity.

| Mode | CPU, run 1 | CPU, run 2 | Elapsed, run 1 | Elapsed, run 2 |
| --- | ---: | ---: | ---: | ---: |
| Normal | 10.74% | 10.94% | 1.944 s | 1.982 s |
| Reduced activity | 3.45% | 3.47% | 5.48 s | 5.86 s |

### Download pacing

Local loopback, measured in kbps. Small files used an artificial 8 ms response delay.
The requested rate is a ceiling. Request overhead limited throughput for small files.

| Selected limit | Single transfer | 8 KiB files | Aurora meter for 8 KiB files |
| --- | ---: | ---: | ---: |
| 250 kbps | 250 | 244 | 244 |
| 500 kbps | 493 | 488 | 488 |
| 1 Mbps | 987 | 975 | 974 |
| 2 Mbps | 1,970 | 1,946 | 1,943 |
| 5 Mbps | 4,921 | 4,111 | 4,107 |
| 10 Mbps | 9,840 | 4,131 | 4,129 |

Four transfers already open when throttling started took 539 ms combined to consume
16 KiB at 250 kbps. The calculated minimum was about 524 ms.

### Functional checks

- Native Windows tests used isolated portable profiles. They covered applying and undoing
  the preset, restoring the multiplayer-only choice, switching session speed by keyboard
  and mouse, comparing and clearing activity samples, and reopening the launcher.
- Local server fixtures covered failed pings, retries, incorrect echoes, previous medians
  and pausing during a request. A local Windows check confirmed that the selected
  adapter's traffic agreed with aggregate readings on a PC with one active physical adapter.
- An isolated child process verified Windows priority changes, restoration and preservation
  of a manual change. A controlled CPU workload verified the app ranking.
- Six Java 25 startup checks passed with the generated memory arguments. Four reproduced
  failures with the old minimum. Two compatible cases retained their original minimum.
- The final offline workspace run passed **289 tests** with **6 ignored** and no failures.
  The debug executable built, the release configuration passed `cargo check`, and
  formatting and whitespace checks passed for the reviewed changes. Existing unused-code
  warnings remain. No release package was built or published.

## Scope and handoff

These results measure launcher behavior. A live competitive match, frame rate, input
latency, internet capacity and server packet loss were not measured. The best sustained
download rate depends on the connection. **After play** is the conservative choice for
a match. A second launch may need a temporary speed change.

Changes remain in the shared working tree. No commit, push or release was made. Disposable
profiles, fixtures and superseded build outputs were removed. Cleanup reclaimed about
34 GiB across the thread. The current debug build and reusable Cargo caches remain in
the normal target directory.
