# SuperDesktop UTIT shell-parity

- Run: `shell-parity`
- Decision: `Failed`
- Partial: `false`
- Host: Windows build 26200, 1 monitor(s)

| Case | State | Duration | Reason |
|---|---:|---:|---|
| UTIT unit and fixture tests | `Passed` | 2316 ms | passed |
| Taskbar model and GUI contracts | `Passed` | 7500 ms | passed |
| SuperDesktop production composition contracts | `Passed` | 6289 ms | passed |
| Normal product paths are independent from Windows Explorer | `Passed` | 354 ms | passed |
| UTIT strict OpenSpec validation | `Passed` | 1110 ms | passed |
| Locked offline workspace tests | `Passed` | 19937 ms | passed |
| Workspace Clippy warnings as errors | `Passed` | 3727 ms | passed |
| Product workspace release build (running UTIT excluded) | `Passed` | 10314 ms | passed |
| Live taskbar rows and labels | `Failed` | 2720 ms | nonzero-exit;missing-artifact:taskbar/report.json;missing-artifact:taskbar/taskbar.png |
| Taskbar application left/right pointer parity | `Skipped` | 0 ms | fail-fast |
| Owned Start home and all apps | `Skipped` | 0 ms | fail-fast |
| Explorer-free visible and hidden notification icon pointer parity | `Skipped` | 0 ms | fail-fast |
| Desktop marquee selection | `Skipped` | 0 ms | fail-fast |
| Explorer-free Show desktop cycles | `Skipped` | 0 ms | fail-fast |
| Explorer-free notification center | `Skipped` | 0 ms | fail-fast |
| Explorer-free input and volume left/right pointer parity | `Skipped` | 0 ms | fail-fast |
| Volume pointer and keyboard recovery across status-host generations | `Skipped` | 0 ms | fail-fast |
| Explorer-free taskbar resize and lock | `Skipped` | 0 ms | fail-fast |
| Owned taskbar context topmost and AppBar fallback survival | `Skipped` | 0 ms | fail-fast |
| Owned input and volume context topmost | `Skipped` | 0 ms | fail-fast |
| Explorer-free taskbar auto-hide | `Skipped` | 0 ms | fail-fast |
| Explorer-free taskbar hover previews | `Skipped` | 0 ms | fail-fast |
| Owned-shell native Win+Shift+S with bounded inbox Explorer broker | `Skipped` | 0 ms | fail-fast |
| Standalone Windows key opens and closes owned Start | `Skipped` | 0 ms | fail-fast |
| Owned-shell minimized windows stay taskbar-only and restore exactly | `Skipped` | 0 ms | fail-fast |
