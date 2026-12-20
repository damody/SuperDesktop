# Desktop interaction baseline

Measured with the release hosts before changing provider refresh or Start search.
Run `python scripts/measure-desktop-interaction.py target/release` on Windows
from the SuperDesktop checkout.

| Measurement | Result |
| --- | --- |
| Taskbar snapshots while idle | 50 requests in 5.04 seconds (9.92/s), one distinct reply |
| Applications, settings and files | 141.29 ms median, 147.56 ms maximum |
| Applications and settings | 0.29 ms median, 0.44 ms maximum |

The probe reproduces the worker's polling schedule and talks to the real hosts.
Each search configuration runs seven times against a private fixture containing
9,001 files and a Start Menu shortcut. Search timings measure the provider round
trip that the Start view previously spent waiting on the UI thread. They exclude
the view's 50 ms debounce and rendering time. Taskbar counts cover the state
provider, while the view's separate Windows window enumeration is outside the
probe.

After enabling taskbar subscriptions, the same hosts delivered the initial
snapshot and zero further snapshots across five idle seconds. Run the probe
with `--subscribed-taskbar` to check initial delivery, idle traffic and clean
shutdown. A separate Windows test creates, renames and destroys a private hidden
window while checking that the inventory changes between full reconciliations.

The host reconnect check runs the Windows provider as a private child, forcibly
terminates it, then waits for the production client to resubscribe. A Windows 11
build 26300 run received a replacement full snapshot 1,030 ms after disconnect,
including the one-second restart delay. A regression test gives the replacement
host an earlier wall-clock generation and confirms that its snapshot replaces
the previous state. An idle probe on the same machine observed one subscription
and zero updates across five seconds. Set `SUPERDESKTOP_TEST_TASKBAR_HOST` to the absolute
path to the built `taskbar-state-host.exe` and run
`cargo test -p superdesktop-app --lib real_host_resubscribes_after_disconnect -- --ignored --nocapture`.

The Start search worker test holds the file provider busy for its entire
two-second deadline. The settings batch was available after 1.77 ms on one
Windows run and remained usable after the file provider timed out. That timing
starts at background dispatch and excludes the 50 ms input debounce, icon
loading and rendering. Run the test with
`cargo test -p taskbar-ui --lib settings_arrive_while_files_wait -- --nocapture`.

On Windows 11 build 26300, the same 9,001-file fixture was used to compare
release hosts before and after using each directory entry's type during
launcher searches. The application, settings, and file provider round-trip
median went from 221.94 to 18.55 ms, and the maximum went from 235.71 to
27.32 ms. The application and settings median went from 0.65 to 0.57 ms.
Each configuration used seven requests per build. The separate Start UI
debounce and rendering are outside this timing. The JSON pair is under
`target/folder-search-compare-7768d015cbeb4617af979a071e4119ff`.

Run `scripts/verify-start-indexed-search.ps1` with the release SuperDesktop
executable and SuperExplorer executable. Both runs use a hidden taskbar and Start
window with a private user profile. The fixture invokes the production launcher
callback and commits text through Start's input handler. The ready system-volume
index delivered local results after 72–75 ms and indexed results after 804–845 ms
across two runs. With the index absent, local results arrived in 69–79 ms. These timings are from
committed input to observation in the Start view and include the 50 ms debounce
and a polling interval of up to 15 ms. Reports are under
`target/start-indexed-verification-92b51891de764a27a3b32308db74f18c` and
`target/start-indexed-verification-cbe9237444f046dc9602e3f2ce22a2e6`.

### Taskbar display and resume events

An owned taskbar window coalesces display, DPI, work-area, and resume messages
until the next 50 ms foreground reconciliation tick. Resume triggers a full
window inventory refresh. A two-second geometry reconciliation covers missed
messages, and a failed geometry update retries after 500 ms. The last applied
geometry is recorded only after the native move succeeds. An existing taskbar
is hidden when its display is missing from a successful topology snapshot.
The taskbar stays hidden until it has been repositioned on the returning
display. Its auto-hide worker uses the refreshed monitor geometry.

The native subclass test uses a private window and sends synthetic display,
work-area, and power messages to it. A separate virtual topology test removes
and restores a secondary display, retries an unacknowledged geometry update,
and checks the height after a DPI change. The reconnect fixture moves the
secondary display to the other side of the primary display. A native window
test verifies that a suppressed taskbar stays hidden during repositioning and
restores without changing foreground focus. Physical hot-plug, actual sleep and
resume remain separate checks. Run `scripts/verify-taskbar-monitor-discovery.ps1`
with the release executable to add a synthetic secondary display through the
production discovery path in a hidden preview. The fixture verifies that the
primary-only setting skips the display, enabling all displays creates one new
taskbar, and repeated discovery keeps both existing windows. It also opens and
closes Start from the new taskbar. This fixture leaves AppBar registration and
the physical display configuration untouched.

## Preview notification refresh

The Windows preview trace recorded three notification-host timeouts and then
repeated restart-capacity errors. Its foreground refresh waited 100 ms per
request. In a separate run, the preview-mode notification host returned 22
snapshots at 350 ms intervals, with a maximum round trip of 609.3 ms. Periodic
refresh now reads one outstanding snapshot without waiting on the UI thread.
After three failures it waits ten seconds to retry. Preview startup checks
existing notification access without requesting it.

## Process resources

Use `scripts/measure-desktop-process-tree.ps1` with the live PIDs and a
scenario label for each run. Keep the scenario, display setup, enabled
features, sample count, and interval the same. For Windows Explorer, pass
`-RootOnly` so unrelated applications it started stay out of the total.
Include separately started providers as additional roots where applicable.
The sampler measures CPU time between successful samples and reports CPU
as a percentage of one core. Private bytes are summed across processes.
Summed working sets can count shared pages more than once. CPU from
processes created or retired between samples is outside the measurement.

### Desktop redraws while idle

Run `scripts/measure-desktop-idle-preview.ps1 -Executable target/release/superdesktop-app.exe -Scenario "desktop idle"`
from the SuperDesktop checkout. The timed preview uses a private settings
directory and opens the desktop below existing windows without activating it.
It omits its taskbar and therefore measures the desktop surface alone. The
script waits five seconds before collecting 18 samples at 500 ms intervals.

On Windows 11 build 26300, using the same release build with only the
unchanged-transfer-status check disabled for the before run:

| Measurement | Before | After |
| --- | ---: | ---: |
| Mean CPU, one core | 6.64% | 2.35% |
| P95 CPU, one core | 22.82% | 7.27% |
| P95 private memory | 470.8 MiB | 468.0 MiB |
| P95 working set | 180.9 MiB | 173.8 MiB |
| Peak processes | 2 | 2 |
| Time sampled | 11.32 s | 11.94 s |

The transfer loop still drains completions every 50 ms. It now renders only
when visible transfer status changes or a completed operation requires an
authoritative desktop refresh. A separate five-second trace after a two-second
warmup recorded 80 desktop frames before the change and zero afterward.

On the same machine, the subscribed taskbar provider sent zero idle updates in
five seconds. The search provider measured a 0.31 ms median for applications
and settings and a 144.26 ms median when including the 9,001-file fixture.

### Start menu opening

Run `scripts/measure-start-opening.ps1 -Executable target/release/superdesktop-app.exe`.
The fixture invokes the production taskbar launcher callback ten times with a
private settings directory. It opens and closes the regular Start view while
both windows are hidden, without activating them or registering an AppBar or
shell hook. GPUI draws the scene before its open call returns.

| Windows 11 build 26300 | First draw | App catalog merged |
| --- | ---: | ---: |
| First Start open after preview initialization | 10.46 ms | 24.47 ms |
| Median of nine subsequent opens | 12.04 ms | 12.51 ms |
| Slowest subsequent open | 14.41 ms | 15.24 ms |

Both timers start at launcher dispatch. The draw timer ends after building the
first GPUI scene, and the catalog timer ends after applying the background list
to the Start model. Physical input delivery, compositor presentation, and icon
loading are outside these timings. Physical click-to-display timing and a
matched Windows Explorer and WinRust desktop comparison remain to be measured.

For a placement check, add `-VerifyPlacement -TaskbarEdge top`, then repeat with
`-TaskbarEdge bottom`. The fixture uses real Windows client bounds on a separate
desktop with seeded task data. It opens Start ten times and checks the gap to
the taskbar on the selected side. AppBar registration and screen presentation
are outside this check. Use the default hidden fixture for latency comparisons.

### Start preview process footprint on Windows 11

Build WinRust `topbar.exe` with `cargo build --locked --release -p topbar` from
the upstream release tag you want to test. Run the following with that binary
and the SuperDesktop release with its adjacent provider executables:

```powershell
pwsh -File scripts/measure-start-preview-footprint.ps1 `
  -SuperDesktopExecutable <path-to-superdesktop-app.exe> `
  -WinRustTopbarExecutable <path-to-topbar.exe> `
  -OutputDirectory <new-output-directory>
```

The runs alternate product order and use private, non-interactive Windows
desktops. SuperDesktop starts its taskbar and provider processes. The harness
measures it with Start closed, then clicks its Start button and measures it
with Start open. WinRust runs its upstream `--preview start` mode, which opens
only the Start panel. Both use fresh local settings and the same machine-wide
Start menu shortcuts. Each measurement starts after five seconds of warmup.
The harness saves the measured executable hashes, overall and per-process
counters, and individual samples.

Use the closed and open SuperDesktop samples to inspect the additional
footprint of opening Start. The standalone WinRust panel sample describes its
preview process. A whole-shell ratio requires both programs running with a
taskbar and equivalent providers, desktop ownership, and indexing state in an
isolated Windows session. The preview does not issue a file search or measure
click-to-display latency.

Use `-IsolateRendering` in place of `-WinRustTopbarExecutable` to measure
SuperDesktop before opening Start, while it is open, and after closing it.
Two runs each use the regular Start view, the same view with icon loading
disabled, and a flat background in the same-size window. The comparison keeps
the background catalog load and native window configuration in all three
modes. `-FullOnly` repeats the normal Start lifecycle for release comparisons.

To check the DirectX renderer after changes to its scratch targets, build and
run the test window on a private desktop:

```powershell
cargo build --locked --offline --release -p taskbar-ui --example directx_render_targets_headful
pwsh -File scripts/verify-directx-render-targets.ps1 `
  -Executable target/release/examples/directx_render_targets_headful.exe
```

The test runs DirectComposition and the HWND swap chain separately. Each run
paints a solid frame, a vector path, a path with nested content and backdrop
blur, and both effects again after resizing. A second resize returns to a solid
frame before applying blur alone. The report records the painted dimensions
and fails on renderer errors. If the vendored renderer changed since the
previous build, clean the `gpui_windows` release package from the target
directory first so Cargo recompiles it from the updated vendor sources.

### Matched release preview on 2026-12-20

Windows 11 build 26300, 32 logical processors. The earlier Start benchmark
executable and SuperDesktop `7bd0e437` used the same adjacent provider binaries,
the light theme, and separate fresh settings directories. Capture the full
preview with `measure-desktop-idle-preview.ps1 -WithTaskbar`. Each idle sample
series starts after five seconds. The CPU percentages are relative to one
logical core.

| Measurement | Earlier benchmark binary | `7bd0e437` |
| --- | ---: | ---: |
| First Start draw | 19.32 ms | 17.62 ms |
| Warm Start draw median | 18.53 ms | 20.34 ms |
| Warm Start draw maximum | 24.28 ms | 26.43 ms |
| Warm Start catalog median | 19.34 ms | 21.17 ms |
| Idle CPU mean | 9.62% | 28.08% |
| Idle CPU P95 | 20.30% | 49.29% |
| P95 private memory | 785.2 MiB | 529.0 MiB |
| P95 summed working set | 142.6 MiB | 235.2 MiB |
| Peak observed processes | 5 | 5 |

The current preview exited cleanly. The earlier preview delivered all 18 idle
samples before timing out during shutdown. The sampler preserves these samples
before checking how the preview exits. The idle measurement is one series per
build, with 13.48 and 14.62 seconds of samples respectively. Repeat the pair
before attributing the CPU difference to a particular change. Reports and
executable hashes are under `target/matched-perf-9d81ead2f6d04cd9bf6ecd3b8a7eae60`.

### Shared system status host on 2026-12-20

Two full release previews on the same Windows installation used identical
provider binaries, the light theme, and separate fresh settings directories.
Both exited cleanly after five seconds of warmup and 18 samples at 500 ms
intervals. CPU percentages are relative to one logical core.

| Idle measurement | `7bd0e437` | Shared status provider |
| --- | ---: | ---: |
| Peak system status processes | 2 | 1 |
| Peak observed processes | 5 | 4 |
| CPU mean | 30.44% | 14.71% |
| CPU P95 | 54.62% | 26.34% |
| P95 private memory | 565.8 MiB | 529.0 MiB |
| P95 summed working set | 234.4 MiB | 218.9 MiB |

Sample JSON is under `target/status-worker-perf-0eab9f6c81d34bfabdfa9dfe43552f46`.
The Windows integration test `real_status_host_restarts_after_disconnect`
also verified a fresh snapshot from a replacement process after terminating
the host owned by the test.
