# SuperDesktop UTIT shell-parity

- Run: `shell-parity-2`
- Decision: `Failed`
- Partial: `false`
- Host: Windows build 26200, 1 monitor(s)

| Case | State | Duration | Reason |
|---|---:|---:|---|
| UTIT unit and fixture tests | `Passed` | 2167 ms | passed |
| Taskbar model and GUI contracts | `Passed` | 4026 ms | passed |
| SuperDesktop production composition contracts | `Passed` | 1114 ms | passed |
| Normal product paths are independent from Windows Explorer | `Passed` | 355 ms | passed |
| UTIT strict OpenSpec validation | `Passed` | 1717 ms | passed |
| Locked offline workspace tests | `Passed` | 9213 ms | passed |
| Workspace Clippy warnings as errors | `Passed` | 606 ms | passed |
| Product workspace release build (running UTIT excluded) | `Passed` | 556 ms | passed |
| Live taskbar rows and labels | `Passed` | 10116 ms | passed |
| Taskbar application left/right pointer parity | `Passed` | 9158 ms | passed |
| Owned Start home and all apps | `Passed` | 15410 ms | passed |
| Explorer-free visible and hidden notification icon pointer parity | `Failed` | 28281 ms | nonzero-exit;missing-artifact:notifyicon/report.json;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Desktop marquee selection | `Failed` | 8503 ms | nonzero-exit;missing-artifact:desktop/report.json |
| Explorer-free Show desktop cycles | `Failed` | 6797 ms | nonzero-exit;missing-artifact:show-desktop/light-row1-report.json;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Explorer-free notification center | `Failed` | 2018 ms | nonzero-exit;missing-artifact:notifications/light-report.json;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Explorer-free input and volume left/right pointer parity | `Failed` | 1668 ms | nonzero-exit;missing-artifact:system-status/headful-report.json;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Volume pointer and keyboard recovery across status-host generations | `Failed` | 5743 ms | nonzero-exit;missing-artifact:volume-recovery/headful-report.json;missing-artifact:volume-recovery/pointer-recovered.png;missing-artifact:volume-recovery/keyboard-recovered.png |
| Explorer-free taskbar resize and lock | `Failed` | 2168 ms | nonzero-exit;missing-artifact:resize/headful-report.json;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Owned taskbar context topmost and AppBar fallback survival | `Failed` | 6545 ms | nonzero-exit;missing-artifact:topmost-runtime/headful-report.json |
| Owned input and volume context topmost | `Failed` | 6900 ms | nonzero-exit;missing-artifact:system-context-topmost/headful-report.json |
| Explorer-free taskbar auto-hide | `Failed` | 7349 ms | nonzero-exit;missing-artifact:auto-hide/headful-report.json;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Explorer-free taskbar hover previews | `Failed` | 3930 ms | nonzero-exit;missing-artifact:hover-preview/headful-report.json;missing-artifact:hover-preview/hover-preview.png;recovery-report-read:系統找不到指定的檔案。 (os error 2) |
| Owned-shell native Win+Shift+S with bounded inbox Explorer broker | `Failed` | 6646 ms | nonzero-exit;missing-artifact:screen-snip/headful-report.json;missing-artifact:screen-snip/screen-snip.log |
| Standalone Windows key opens and closes owned Start | `Failed` | 6343 ms | nonzero-exit;missing-artifact:win-key-start/start-open.png;missing-artifact:win-key-start/win-key-start.log |
| Owned-shell minimized windows stay taskbar-only and restore exactly | `Failed` | 5842 ms | nonzero-exit;missing-artifact:minimized-window-shelf/minimized-desktop.png;missing-artifact:minimized-window-shelf/minimized-window-shelf.log |
