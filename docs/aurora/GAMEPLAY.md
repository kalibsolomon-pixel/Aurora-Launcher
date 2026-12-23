# Competitive play in Aurora Launcher

Open **Settings → Gameplay**. **Competitive mode** starts off. After you turn it on, **Ready**
means Aurora is waiting for a game. **Active** means the limits are in effect.

Choose **Apply preset** to turn on Competitive mode, **Reduce launcher activity** and
**Pause background requests**, and set **Content download speed** to **After play**.
Finish required installs first. The preset keeps your Quick Play, live output and CPU
priority choices. **Undo preset** restores the previous settings until you edit another
Competitive mode setting or restart Aurora.

If you want these settings only for launches straight into a server or Realm, enable
**Only for multiplayer Quick Play**. Joining from Minecraft’s menu won’t activate that option.
Returning to the menu keeps the limits in place until the last matching game closes.

## Choosing a download speed

| What you need | What to select |
| --- | --- |
| Hold new downloads during a match | **After play**. Open requests share 250 kbps. New requests and retries wait. |
| Keep a download moving slowly | **250 kbps** or **500 kbps**. |
| Let installs progress while playing | Start at the default **1 Mbps**. Try **2**, **5** or **10 Mbps** if the connection stays stable. |
| Remove the speed cap and keep the other settings | **Unlimited**. |

Large files can arrive in several parts. **After play** lets an open part finish at the
shared limit, then holds the next request. Waiting for play to end does not use up the
download timeout. **Reduce launcher activity** also postpones automatic library, world and
server list scans. Opening those pages can still load the information you request.

The cap covers mods, packs, Aurora Client, Ephemera, launcher updates and game files
for additional launches. All these downloads share the same limit. Network buffers can
cause short bursts. Sign-in, metadata, Minecraft traffic and other apps are outside the cap.
Aurora leaves the PC’s network routing and adapter settings unchanged.

A second launch can wait for files when **After play** is selected. Use **This session**
in Gameplay, the progress panel, a release review or Update Center to resume downloads.
Pick the speed marked **(saved)** to restore your preference. Your temporary choice also
ends when the last matching game closes, you disable Competitive mode or you change the
saved speed.

## Checking a server

Before joining, click the ping or **Retry ping** on a saved server. Aurora sends three
Minecraft status pings and reports the median, range and reply count. On Windows it can
also identify Wi-Fi or Ethernet if all replies use the same local address on a physical adapter.
With three replies, **Adapter traffic** shows average incoming and outgoing traffic between the
first and last replies. It includes all apps using that adapter and the check itself. Aurora sends
no extra test traffic. The reading shows how busy the adapter was during the check.

Try one change at a time, such as pausing a download or switching to Ethernet. Repeat the
check within ten minutes to compare the previous median, connection and traffic. Both checks need
three replies from the same saved address with the same Minecraft protocol. The comparison
stays in memory. These short checks cannot predict in-game latency or measure packet loss.

**Pause background requests** defers saved-server pings, missing artwork and automatic
account avatar refreshes until play ends. If a check is underway, Aurora closes the
connection and discards partial results. Cached results stay visible. Automatic pings
resume from the current saved list. Run manual checks again when ready. Interrupted
icon and avatar downloads restart after play. Opening Skins can still load a preview on
demand. Shared metadata lookups already underway can finish.

## Checking the PC on Windows

**Check activity** takes one two-second sample. It sends no test data. Choose **Check again**
after making a change to see the last two samples side by side.

- **Total CPU** includes other programs. **Launcher CPU** is Aurora’s share of total CPU
  capacity and excludes Minecraft. **Available RAM** is measured at the end of the sample.
- **Receiving** and **Sending** combine traffic on active physical adapters, including
  local traffic and network overhead. Errors and discards count events on those adapters.
- **Aurora downloads** measures the content Aurora read during the sample, even with the
  cap off. Buffering can make this differ from the adapter reading.
- **Check app CPU** also shows up to three busy executable names in your Windows session.
  Aurora groups processes by name and skips itself, inaccessible processes and apps using
  less than 0.1% of total CPU. A regular check removes the names.

**Clear results** removes both samples. Closing Settings also clears them. **Open Task Manager**
lets you review CPU use and other apps’ network traffic. Pause large downloads or cloud sync
in their own apps. Aurora leaves those processes running at their existing priorities.

The Windows shortcuts open Game Mode, Captures, Startup apps, Network & internet and
Delivery Optimization settings. Changes you make there can persist after Aurora closes.

## Reducing background work

- **Reduce launcher activity** shares a single worker across scans, local imports, mod staging,
  file verification, extraction and cache saves. Windows runs these jobs at background
  priority when available. Aurora processes up to two new Java, library or asset files at
  once so a download can overlap verification. Additional launches may take longer.
- Busy live logs and progress panels refresh up to five times a second in this mode.
  Aurora pauses background skin previews and loading animations, and checks caches and
  playtime every 15 seconds. It still monitors game exits and saves the full session.
- **Skip live game output** avoids starting log readers and buffering live output on the
  next eligible launch. Minecraft’s own logs and your usual display preference stay unchanged.
- **Hide main window on launch** closes the main window when Minecraft starts and reopens
  it after the last game closes. You can reopen Aurora during play. This is the same
  preference as in Customization and works with Competitive mode off.
- On Windows, the optional **Give Minecraft more CPU priority** setting starts off.
  It raises directly launched games from
  Normal to Above normal. Disabling it or Competitive mode restores Normal during play.
  Aurora skips launch wrappers and leaves external priority changes alone.

## Tuning Java for one instance

In an instance’s **Settings → Performance mode**, **Use fewer Java workers** sizes Java’s worker
pools for about three quarters of the available logical CPUs. It requires Java 17 or newer and
at least six logical CPUs. Aurora skips this adjustment if JVM flags or the Java environment
specify thread counts or reference an options file. Try it if loading chunks
interferes with other apps, and turn it back off if loading becomes too slow. On a Fabric instance
with frame reporting, choose **Default vs fewer Java workers** in **A/B Benchmark** to compare
both settings on the same target. Each run leaves your saved worker preference unchanged.

The memory suggestion accounts for custom heap limits in the instance, the launcher’s
Java defaults and explicit maximum sizes in `_JAVA_OPTIONS`. If that environment variable
sets a maximum or initial heap below Aurora’s saved minimum, Aurora skips the generated
minimum for that launch. Performance mode picks a low-latency garbage collector, and Balanced does
the same when Ephemera is enabled and Aurora supplies Java. Aurora skips automatic collector tuning
when an options file, a custom collector, or inherited Java memory flags could conflict. Saved memory
settings stay in place.

## Reproducing local benchmarks

Run each test separately from the repository root. The file test hashes 8 GiB per run
by rereading 32 MiB of temporary files. It reports time and, on Windows, process CPU use.
The download test uses a local loopback server and artificial response delays.
Neither test starts Minecraft or measures frame rate or server latency.

```sh
cargo test --workspace --locked --offline bench_gameplay_verification -- --ignored --nocapture --test-threads=1
cargo test --workspace --locked --offline bench_download_concurrency_loopback -- --ignored --nocapture --test-threads=1
```
