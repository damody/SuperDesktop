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

The Start search worker test holds the file provider busy for its entire
two-second deadline. The settings batch was available after 1.77 ms on one
Windows run and remained usable after the file provider timed out. That timing
starts at background dispatch and excludes the 50 ms input debounce, icon
loading and rendering. Run the test with
`cargo test -p taskbar-ui --lib settings_arrive_while_files_wait -- --nocapture`.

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
