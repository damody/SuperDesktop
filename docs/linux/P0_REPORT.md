# P0 報告：Linux 能編譯、能測試（2026-12-20）

## 結論

整個 workspace 在 Linux（Ubuntu 24.04、x86_64）**0 error**，測試 **490 通過、0 失敗、14 忽略**。
從 Linux 對 Windows target（`x86_64-pc-windows-msvc`）做 `cargo check`，結果仍是 **0 error**，warning 也和改動前的基準一樣，只有兩個：`taskbar_catalog`、`from_locale` 未使用。

## 做了什麼

### 平台層

- 新增 `crates/platform-linux`（約 9k 行）。它的 `common::<模組>` 對外介面和 `platform-win` 一樣。
- `platform-win` 在 Linux 上改成 `pub use platform_linux::common`，所以共用 crate 呼叫 `platform_win::common::…` 的地方完全不用改。
  - 原本計畫用 Cargo 相依改名（計畫 D1），但 Cargo 不允許同一個相依在不同 target 指向不同路徑，所以改用這個作法。
- `platform-linux` 整個 crate 加了 `#![cfg(target_os = "linux")]`，相依也只在 Linux 才引入。這樣 Windows 的 `--workspace` check 不受影響。

**底層實作**

| 項目 | 作法 |
|---|---|
| X11／EWMH | x11rb＋randr，涵蓋視窗清單、啟用、最小化、關閉、dock 與 strut、工作區 |
| 系統匣 | D-Bus StatusNotifierItem：能當 watcher 就自己當，否則以 host 身分註冊 |
| 通知 | `org.freedesktop.Notifications`：名稱可取得就當 server，取不到就用 BecomeMonitor 旁聽 |
| 工作列進度／提醒 | Unity LauncherEntry |
| 應用程式 | Desktop Entry 解析、圖示主題（PNG 與 SVG）、`gio`／`gnome-control-center` 啟動 |
| 系統狀態 | wpctl／pactl、nmcli、`/sys/class/power_supply`、fcitx5／IBus |
| 外部指令 | 一律設逾時；逾時就殺掉整個 process group |

**新元件**

- `taskbar-state-host` 有了 Linux 版（`src/linux.rs`）。它把 LauncherEntry 的進度與 urgent 狀態對應到同一個 desktop entry 的工作列視窗，協定和 Windows 版相同。
- `superdesktop-app` 在 Linux 上新增兩項行為：
  - **自動改走 XWayland**：GNOME Wayland 沒有 layer-shell，也不能自訂視窗位置，所以預設改走 XWayland。設 `SUPERDESKTOP_BACKEND=wayland` 可保留原生 Wayland。
  - **`--shell-action <名稱>`**：給桌面環境的全域快捷鍵用，經 Unix socket 通知正在執行的 SuperDesktop。
- GNOME 高對比開關的偵測改用 `gsettings monitor`，對應 Windows 的 `WM_SETTINGCHANGE`。

### 共用程式的改動（一律加 `cfg`，Windows 行為不變）

詳見最後一節的清單，交接文件也會再列一次給使用者在 Windows 上確認。

### 建置工具

| 腳本 | 用途 |
|---|---|
| `scripts/linux/prepare-vendor.sh` | 在 repo 外建一份 checksum 正確的 vendor 複本，處理 CRLF 造成的 checksum 不符 |
| `scripts/linux/cargo.sh` | `--offline`，並指定 vendor 複本與 target 目錄 |
| `scripts/linux/check-windows.sh` | 從 Linux 對 Windows target 做 type check |

`check-windows.sh` 的細節：

- 它用替身的 cc、ar 與 llvm-rc，讓 psm 和 embed-resource 的 build script 能跑完。`cargo check` 不做連結，所以替身只需要建出空檔。
- 本次修正了一個問題：PATH 上原本放了名叫 `cc` 的替身，會頂替 build script 的主機連結器，導致產出空的執行檔。現在 PATH 上只放 `llvm-rc.exe`。

### vendor

- 新增 211 個套件，包括 gpui_linux、wgpu、x11rb、zbus 等。既有套件的版本都沒變。
- 補回原本缺漏的 25 個 `build/` 檔案（fluent-uri、clang-sys、object、rustversion、thiserror）。Windows 全新 clone 也會遇到這個缺漏。

## Linux 上忽略的測試（14）

| 測試 | 原因 |
|---|---|
| `bc7_*_icon_payload_is_directly_renderable`（desktop-ui、taskbar-ui） | Linux 不做 BC7 壓縮（`intel_tex_2` 需要 libstdc++ 連結） |
| shell-installer 的 4 個測試 | 測的是 Windows Shell 登錄路徑（Winlogon `Shell` 值） |
| superdesktop-guardian 的 1 個測試 | 測的是 Windows 終端路徑 |
| superdesktop-utit 的 3 個測試 | 會執行 `powershell.exe`／`certutil.exe` |
| 其餘 4 個 | 原本就是 ignore |

另外有幾個測試只在 Windows 編譯，在 Linux 上直接不存在：

- `superdesktop-app` 的 shell 登錄與 guardian 測試模組
- `taskbar-state-host` 的 ITaskbarList3 fixture 測試
- `explorer-bridge` 的 launcher 測試

## 測試改成跨平台的部分（Windows 斷言不變）

這些測試的 Windows 分支保留原本的斷言，只是另外加了 Linux 分支：

| 位置 | 改法 |
|---|---|
| `desktop-ui` operations | 非法檔名的範例改成 `bad/name.txt`，兩個平台都不合法 |
| `explorer-bridge` repair | Linux 用 POSIX 路徑 |
| `explorer-bridge` `redact()` | 分隔字元改用 `MAIN_SEPARATOR`；Windows 上仍是 `\` |
| `superdesktop-app` 已關閉釘選的排序 | Linux 用 `.desktop` 路徑 |
| `taskbar-ui` start／start_search | Linux 用 POSIX 路徑與 `gnome-control-center` 設定 id |

## 需要在 Windows 確認的共用程式改動

1. **`compile_error!`**：各 crate 的條件從 `not(windows)` 改成 `not(any(windows, target_os = "linux"))`。
2. **`superdesktop-app/src/lib.rs`**：
   - shell 登錄、guardian 與 Explorer 關閉相關的函式加上 `#[cfg(windows)]`。
   - `run_product_for` 的三個接管步驟改成 `#[cfg(windows)] if …`。
3. **`surface_runtime.rs`**：
   - 新增 `gpui_platform()`。Windows 版內容等同原本的 `WindowsPlatform::new(false)`。
   - 新增 `return_to_default_shell()`。Windows 版內容等同原本 `restore_default_explorer_registration` 加 `recover_explorer_shell` 的組合。這兩個 helper 放在 `fn options` 前面，所以原始碼 token 測試仍然找得到 `recover_explorer_shell()`。
   - `hwnd()` 的 Windows 分支不變，非 Windows 改讀 X11 window id。
4. **`main.rs`**：`--guardian-parent-fixture` 分支加上 `#[cfg(windows)]`；Linux 專屬區塊放在 `#[cfg(target_os = "linux")]` 裡。
5. **examples 與 fixture binary**：
   - 涵蓋 platform-win 15 個、desktop-ui 3 個、taskbar-ui 4 個、superdesktop-app 1 個 example，以及 `taskbar-progress-fixture`。
   - 原內容搬進 `#[cfg(windows)] mod windows_example`；非 Windows 的 `main` 只印一行說明。
   - 若 Windows 原本有回傳 `ExitCode`，改寫成 `std::process::ExitCode`。
6. **`taskbar-state-host`**：Windows 程式搬進 `mod windows_host`，`tests/host_process.rs` 的 fixture 測試加上 `#[cfg(windows)]`。
7. **`shell-installer`**：
   - `share_mode`、`custom_flags`、`creation_flags` 與相關 import 包在 `cfg(windows)` 裡。
   - 4 個測試在非 Windows 上 ignore。
8. **`explorer-bridge`**：
   - `command.rs` 的 `target_metadata` 在 Windows 上仍用 symlink_metadata，並排除 reparse point。
   - `resolver.rs` 在非 Windows 上要求候選檔有執行權限。
   - `indexed_search.rs` 的 helper 檔名改用 `EXE_SUFFIX`。
9. **`taskbar-ui`**：
   - `taskbar_pin_source` 可釘選的副檔名改成常數；Windows 仍是 exe 與 lnk。
   - 測試的 GPUI platform 改由 `test_platform()` 建立。
10. **`Cargo.toml`**：`windows`／`intel_tex_2` 移到 `[target.'cfg(windows)'.dependencies]`；`Cargo.lock` 只有新增套件，沒有其他變動。

## 下一期（P1）

面板開窗：在 headless GNOME 的 X11（XWayland）下開出工作列 dock 與 strut、開始選單和桌面，修正執行時期問題並截圖。
