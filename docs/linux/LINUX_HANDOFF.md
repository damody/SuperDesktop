# SuperDesktop Linux（Ubuntu）交接

日期：2026-12-20。計畫見 `docs/UBUNTU_SUPPORT_PLAN.md`，各期細節見 `docs/linux/P0`–`P6_REPORT.md`。

## 總結

SuperDesktop 已能在 Ubuntu（GNOME 46）上建置、測試、封裝與執行。

- **Wayland**：GNOME Shell 經 XWayland。
- **X11**：GNOME on Xorg，以及其他支援 EWMH 的視窗管理員。

這兩種環境都已用安裝好的 release 冒煙，項目包括：

- 工作列
- 開始選單與應用程式搜尋、啟動
- 視窗清單，以及用工作列點擊與 Alt+Tab 切換
- 系統匣、通知、系統狀態面板
- 桌面檔案操作
- 系統效能

Linux 上的 SuperDesktop 不取代桌面環境。它在登入後由 XDG autostart 啟動，與 GNOME 頂列並存。

- `scripts/linux/cargo.sh check --workspace --all-targets`：0 error
- Linux 測試：499 通過、0 失敗、14 忽略（原因見 P0_REPORT）
- Windows target check（`scripts/linux/check-windows.sh`）：0 error；只有基準原本就有的 2 個 warning

## 建置、封裝、安裝、啟動

系統套件（Ubuntu 24.04）：

- **建置**：`build-essential`、`pkg-config`、`libxkbcommon-dev`、`libxkbcommon-x11-dev`、`libxcb1-dev`。
  - 這台機器沒有 `libxkbcommon-x11-dev`，所以連結時用 `LIBRARY_PATH=/home/damody/work/SuperDesktop-host/linkfix`，該目錄裡有一個 `libxkbcommon-x11.so` 的 symlink。
- **執行**：
  - 直接連結：`libxkbcommon0`、`libxkbcommon-x11-0`、`libxcb1`（依 `ldd` 結果）。
  - 執行時才載入：`libvulkan1` 與 Vulkan 驅動（例如 `mesa-vulkan-drivers`），Wayland 用 `libwayland-client0`。

```bash
scripts/linux/cargo.sh build --release -p superdesktop-app -p shell-provider-host -p notification-area-host -p system-status-host -p taskbar-state-host
```

`cargo.sh` 會做下列準備：

- 在 `../SuperDesktop-host` 準備 vendor 副本（修正 CRLF checksum）。
- 準備 SuperExplorer 的 `explorer-i18n` sparse checkout。
- 建置輸出放在 `../SuperDesktop-host/target`。

封裝成 tarball（`SUPEREXPLORER_DIR` 可省略；有給的話會一起打包 SuperExplorer）：

```bash
SUPEREXPLORER_DIR=/home/damody/work/SuperExplorer/target/release scripts/linux/package.sh
```

產出：`../SuperDesktop-host/dist/superdesktop-0.1.0-linux-x86_64.tar.gz`，包含：

- `lib/superdesktop/`：主程式、4 個 host，以及 SuperExplorer
- `share/applications/io.github.damody.SuperDesktop.desktop`
- GNOME Shell 擴充
- `install.sh`、`install-gnome-extension.sh`、`README.txt`

安裝到 `~/.local`。`--autostart` 會加入登入自動啟動；GNOME 擴充在下次登入後生效：

```bash
./install.sh --autostart
```

啟動：

```bash
~/.local/bin/superdesktop
```

不經安裝，直接執行建置輸出：

```bash
/home/damody/work/SuperDesktop-host/target/release/superdesktop-app
```

**全域快捷鍵**：Wayland 不允許程式抓全域按鍵。請在 GNOME 設定 → 鍵盤 → 自訂快捷鍵，把指令綁到：

- 開始選單：`~/.local/bin/superdesktop --shell-action toggle-start`
- Alt+Tab：`alt-tab-forward`／`alt-tab-commit`
- 其他：`show-desktop`、`open-explorer`、`screen-snip`、`notifications` 等

完整清單見 `platform-linux/src/common/shell_hotkey.rs`。

## 功能狀態

說明：✅ 實機（headless GNOME）驗證並截圖；🧪 只有單元測試；⚠️ 部分可用；❌ 做不到。

| 功能 | 狀態 | 備註 |
|---|---|---|
| 工作列 dock，保留工作區 | ✅ | X11 EWMH dock＋strut；GNOME Wayland 走 XWayland（P1） |
| 開始選單、應用程式搜尋、啟動 | ✅ | XDG `.desktop`；啟動的程式取回原本的 `WAYLAND_DISPLAY`（P2）。有 GNOME 擴充時附上 Shell 產生的啟動權杖（`XDG_ACTIVATION_TOKEN`／`DESKTOP_STARTUP_ID`），已開著的程式（例如 VS Code）再啟動一次也能到前景 |
| Super 鍵開開始選單 | ✅ | GNOME 擴充攔截 `overlay-key`，透過 shell.sock 送 `toggle-start`；SuperDesktop 沒在跑時照舊開概覽；停用擴充即恢復 GNOME 原本行為 |
| 開始選單失去焦點就關閉 | ✅ | 開啟後把開始選單從 override-redirect 轉成視窗管理員管理的無邊框置頂視窗再啟用它（GNOME Wayland 只把鍵盤焦點給受管理的 XWayland 視窗，override-redirect 視窗拿到 X 焦點時鍵盤焦點會被清掉，搜尋框打不了字）；點其他視窗即關閉，Esc／Super 關閉時把焦點還給原本的視窗（`popup_focus`） |
| 釘選、已知資料夾、設定搜尋 | 🧪 | `gnome-control-center` 面板對應 |
| 電源（登出、重新開機、關機） | 🧪 | GNOME SessionManager；會真的執行，所以沒有實機測試 |
| 檔案搜尋 | 🧪 | SuperExplorer helper → plocate／locate → XDG 目錄 |
| X11 視窗清單與動作、Alt+Tab、jump list | ✅ | EWMH（P3） |
| GNOME Wayland 原生視窗清單與動作 | ✅ | 需要附帶的 GNOME Shell 擴充（P3） |
| 視窗縮圖預覽 | ❌ | 只顯示標題，原因見下方限制 |
| 虛擬桌面、工作檢視 | 🧪 | EWMH 工作區 |
| 系統匣（StatusNotifierItem） | ✅ | 有 watcher 時以 host 身分接上，沒有時自己擔任 watcher（P4） |
| 通知中心 | ✅ | 旁聽 GNOME 的通知；畫面上的通知仍由 GNOME 顯示（P4） |
| 網路、電源、輸入法 | ✅ | nmcli、`/sys`、fcitx5／IBus（P4） |
| 音量 | ⚠️ | wpctl／pactl。本機讀取正確；隔離會話沒有 PipeWire，所以沒有截圖 |
| 工作列進度／提醒 | ✅ | Unity LauncherEntry（P4） |
| 時鐘與日曆 | ✅ | 各語系都正常（日曆改用時鐘的年月日，不再解析顯示字串） |
| 介面語言切換 | ✅ | 工作列設定 › 外觀 › 語言：自動（跟隨系統）→ 繁體中文 → 简体中文 → English；切換後工作列、開始選單、彈出視窗立即換語言，開始選單的程式名稱也改讀對應的 `Name[zh_TW]`／`Name[zh_CN]`。zh-CN 語系檔還缺 50 個 `desktop-*` 字串，翻譯已備好但尚未加入 SuperExplorer（見下方） |
| 桌面圖示、右鍵選單、重新命名、刪除到垃圾桶 | ✅ | freedesktop Trash（P5） |
| 雙擊資料夾 → SuperExplorer | ✅ | explorer-bridge（P5） |
| 系統效能、處理程序記憶體、磁碟用量 | ✅ | `/proc`、`statvfs`（P5） |
| 主題（深淺色、高對比） | 🧪 | gsettings（P4） |
| 螢幕擷取 | 🧪 | gnome-screenshot／spectacle／flameshot |
| 全域熱鍵 | ⚠️ | Super 鍵以外只有命令列 IPC（`--shell-action`），由桌面環境的快捷鍵觸發；沒有 XGrabKey |
| 單一執行個體 | 🧪 | `$XDG_RUNTIME_DIR/superdesktop/owner.lock` |
| 開機自動啟動、封裝 | ✅ | `install.sh --autostart`、tarball（P6） |
| Shell 取代、Explorer 回收、guardian、installer | ❌ | Linux 不取代桌面環境，這些 crate 在 Linux 是空殼 |
| 原生 Wayland 面板（layer-shell：KDE、sway） | ❌ | 沒有實作；在這些合成器上 SuperDesktop 也走 XWayland |

最終冒煙（P6，`scripts/linux/smoke-release.sh`）：

| GNOME Wayland：開始搜尋 | GNOME Wayland：Alt+Tab | GNOME Wayland：工作列 |
|---|---|---|
| ![](img/p6-wayland-start-search.png) | ![](img/p6-wayland-alt-tab.png) | ![](img/p6-wayland-taskbar.png) |

| X11：開始搜尋 | X11：Alt+Tab、預覽卡、工作列 |
|---|---|
| ![](img/p6-x11-start-search.png) | ![](img/p6-x11-alt-tab.png) |

## 做不到或未做的項目與原因

1. **原生 Wayland 視窗的縮圖預覽**：要經過 portal，並且需要使用者同意。X11 視窗若要預覽，必須用 XComposite 畫進 gpui 的 wgpu 視窗，會與 gpui 的繪製互相衝突。目前預覽卡只顯示標題。
2. **全域按鍵擷取**：Wayland 不允許。改用 `--shell-action`，由桌面環境綁定快捷鍵。
3. **取代 GNOME Shell**：不在範圍內。GNOME 頂列與 dash 仍然存在。
4. **layer-shell 合成器的原生面板**：沒有實作。GNOME（mutter）本來就不支援 layer-shell。
5. **GNOME Wayland 沒裝擴充時**：工作列只看得到 X11 程式，畫面上也沒有提示。要提示必須改共用的 taskbar-ui，所以沒做。
6. **headless 環境沒有實機驗證的項目**：音量面板（沒有 PipeWire）、電源動作（會真的登出或關機）、控制中心面板。

## 需要在 Windows 確認的共用程式改動

原則：Windows 行為不變。改動一律用 `cfg(windows)`、`cfg!(windows)`、`EXE_SUFFIX`，或拆成 Windows／非 Windows 分支。下列項目請在 Windows 上建置並跑一次測試確認。

**P0 建置（細節見 P0_REPORT）**

1. 各 crate 的 `compile_error!` 條件改成 `not(any(windows, target_os = "linux"))`。
2. `superdesktop-app/src/lib.rs`：Shell 登錄、guardian、Explorer 關閉相關函式加 `#[cfg(windows)]`。
3. `surface_runtime.rs`：
   - 新增 `gpui_platform()`、`return_to_default_shell()`，Windows 內容與原本相同。
   - `hwnd()` 新增非 Windows 分支。
4. `main.rs`：`--guardian-parent-fixture` 只在 Windows 編譯；Linux 區塊另外放在 cfg 裡。
5. examples 與 fixture：原內容搬進 `#[cfg(windows)] mod windows_example`。
6. `taskbar-state-host`：程式搬進 `mod windows_host`。
7. `shell-installer`：Windows API 包進 cfg；4 個測試在非 Windows 上 ignore。
8. `explorer-bridge`：
   - `command.rs` 的 metadata 檢查分平台。
   - `resolver.rs` 在非 Windows 上檢查執行權限。
   - `indexed_search.rs` 改用 `EXE_SUFFIX`。
9. `taskbar-ui`：
   - 可釘選副檔名改成常數 `PIN_SOURCE_EXTENSIONS`。
   - 測試改用 `test_platform()`。
10. `Cargo.toml`：`windows`、`intel_tex_2` 移到 `[target.'cfg(windows)'.dependencies]`；`Cargo.lock` 只有新增套件。

**P1–P5**

11. 各 host 與 SuperExplorer 的路徑：`provider_client`、`status_client`、`taskbar_state_client`、`notification_client`、`surface_runtime` 都改成 `format!("…{}", EXE_SUFFIX)`，Windows 上的檔名不變。
12. `taskbar-ui/src/view.rs`：三處 `text_size(px(0.))` 改成 `.map(hide_label_text)`。Windows 仍用 0 號字；Linux 用透明的 1px 字。
13. `surface_runtime.rs`：開始選單開好後再 `activate_window()`，只在 `#[cfg(target_os = "linux")]` 下執行。
14. `explorer-bridge/src/launcher.rs`：在 Linux 上呼叫 `restore_session_display`（cfg）。
15. `superdesktop-app/Cargo.toml`：Linux 相依開啟 gpui 的 `wayland`、`x11` feature。
16. `desktop-ui/src/view.rs`（P5，用 `cfg!(windows)` 隔開）：
    - 按下圖示時把焦點交給圖示。
    - 右鍵選單項目擋下 mouse-down。
17. `taskbar-ui/src/process_memory_view.rs`（P5）：
    - 過濾清單改成「主檔名＋`EXE_SUFFIX`」，Windows 上比對的字串相同。
    - PID 欄寬：Windows 仍是 58px，其他平台是 72px。
18. 測試：
    - `explorer-bridge` 的 `redact` 改用 `MAIN_SEPARATOR`。
    - repair 與 operations 的範例改成跨平台（`bad/name.txt`）。
    - bc7 測試在 Linux 上 ignore。
    - start／start_search 測試依 cfg 選平台路徑。
    - `process_memory_view` 測試改用 `exe()` 產生檔名。

### vendor 的兩個問題（Windows 全新 clone 也會遇到）

1. 有 25 個 `build/` 檔案原本缺漏，已補回並提交（fluent-uri、clang-sys、object、rustversion、thiserror）。
2. 部分 `.cargo-checksum.json` 是用 CRLF 的工作目錄算出來的，但 git 存的是 LF，所以全新 clone 會在 checksum 驗證時失敗。repo 裡的 vendor 沒有修改；Linux 由 `scripts/linux/prepare-vendor.sh` 在 repo 外做一份修正過的副本。Windows 若有 `core.autocrlf=false` 的乾淨 clone，可能也會遇到。

### 共用程式的 bug（Windows 很可能也有，沒有修改）

1. ~~**英文語系的日曆顯示「Calendar unavailable」，通知清單也消失**~~：已修正，`calendar_month` 改用 `StatusRegion::calendar_date`（Windows 同樣受益）。
2. **通知時間以 UTC 顯示**：`notification_time_label`（P4）。
3. **點選桌面圖示後按 F2／Delete 沒反應；右鍵選單項目底下沒有其他圖示時，點了沒反應**：原因是 GPUI 冒泡的順序。Linux 已用 cfg 修正，Windows 若確認有同樣問題，拿掉 `cfg!(windows)` 即可（P5）。
4. **重新命名欄位不支援 Ctrl+A**（P5）。
5. **工作列右鍵選單的「Return to default Explorer」文字被截斷**；在 Linux 上，它的作用等於結束程式（P3）。

## 測試與冒煙工具（`scripts/linux/`）

| 腳本 | 用途 |
|---|---|
| `cargo.sh`、`prepare-vendor.sh`、`check-windows.sh` | Linux 建置、vendor 副本、Windows target 的型別檢查 |
| `headless-session.sh wayland\|wayland-native\|x11 <cmd>` | 隔離的 headless GNOME 會話：獨立的 HOME、XDG 目錄與 session bus |
| `smoke.sh`、`smoke-start-search.sh`、`smoke-windows.sh`、`smoke-wayland-windows.sh`、`smoke-status.sh`、`smoke-desktop.sh`、`smoke-release.sh` | 各期的實機情境，截圖並記錄結果 |
| `tools/`（`build.sh`） | fake-systemd、xwd2png、sni-fixture、fixture-window.js |
| `package.sh`、`install.sh`、`install-gnome-extension.sh` | 封裝與安裝 |

Wayland 模式需要 `SD_FAKE_SYSTEMD=<tools-target>/release/fake-systemd`，例如：

```bash
SD_FAKE_SYSTEMD=../SuperDesktop-host/tools-target/release/fake-systemd scripts/linux/headless-session.sh wayland scripts/linux/smoke-release.sh /tmp/out ../SuperDesktop-host/dist/superdesktop-0.1.0-linux-x86_64.tar.gz
```

## 後續建議

- 在 Windows 上建置並跑測試，確認上面列出的共用程式改動。
- 修正通知時間的共用 bug（日曆已修）。
- SuperExplorer 的 `explorer-i18n/locales/zh-CN/desktop.ftl` 缺 50 個 SuperDesktop 字串（設定頁、開始選單分類、工作檢視），缺的會顯示英文。
- GNOME Wayland 沒裝擴充時，在 UI 上提示。
- 在設定頁加一個「註冊 GNOME 快捷鍵」按鈕。
- 補應用程式圖示：目前 `.desktop` 用的是主題圖示 `user-desktop`。
