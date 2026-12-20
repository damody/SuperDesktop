# SuperDesktop Ubuntu 支援計畫

日期：2026-12-20。目標平台：Ubuntu 24.04（GNOME 46／mutter 46，Wayland 與 Xorg 工作階段）、x86_64。
參考：SuperExplorer 的 Ubuntu 移植（`SuperExplorer/docs/UBUNTU_SUPPORT_PLAN.md`、`docs/linux/LINUX_HANDOFF.md`）。

原則：

- **Windows 行為不變。** Windows 程式碼不改寫，只在必要處加 `cfg`；Linux 實作放在新的平台 crate。共用程式改動列在交接文件給使用者在 Windows 建置確認。
- 本機可以用 `cargo check --target x86_64-pc-windows-msvc` 檢查 Windows 端「編得過」（不能連結、不能跑），每期都跑。
- 做不到的功能要寫清楚原因與替代方案，不假裝有。

## 1. 現況盤點

Workspace 16 個 crate，約 7 萬行，全部假設 Windows（`platform-win`、`taskbar-ui`、`superdesktop-app` 都有 `compile_error!("…only on Windows")`）。

| crate | 行數 | 角色 | Windows 依賴 |
|---|---:|---|---|
| `shell-core` | 1.4k | 模型、reducer、佇列、身分 | 無 |
| `shell-provider-protocol` | 2.9k | 各 host 與 app 間的 JSON 協定（系統狀態、通知、工作列狀態、搜尋、右鍵選單） | 無 |
| `settings-store` | 1.7k | 版本化設定檔 | 無（`explorer-i18n` 來自上層 SuperExplorer） |
| `superdesktop-utit`、`superdesktop-test-support` | 4.3k | 測試執行器、驗證工具 | 無（腳本多為 PowerShell） |
| `platform-win` | 17.6k | **所有 Win32 能力**：工作列視窗清單與動作、AppBar／ShellHook、圖示、開始搜尋、桌面命名空間與檔案操作、系統狀態（音量、網路、電源、輸入法）、系統效能、虛擬桌面、通知、熱鍵（Win 鍵）、Explorer 回收、守護租約、提權、設定檔路徑 | 全部 |
| `taskbar-ui` | 17.4k | GPUI 工作列、開始選單與搜尋、通知區、系統面板、工作檢視、Alt-Tab、工作列設定、效能檢視、磁碟用量 | 經 `platform-win`；測試用 `gpui_windows` |
| `desktop-ui` | 4.2k | 桌面圖示、桌布、框選、檔案操作 | 經 `platform-win` |
| `explorer-bridge` | 1.1k | 解析並啟動 SuperExplorer、索引搜尋 helper、資料夾交接 | `.exe` 名稱、Windows 路徑 |
| `superdesktop-app` | 14.1k | 組合根：開所有視窗、輪詢 host、Shell 接管與回收 | `gpui_windows::WindowsPlatform`、`platform-win` |
| `notification-area-host` | 1.6k | 獨立行程：通知區（NotifyIcon 相容層） | `platform-win` |
| `system-status-host` | 0.6k | 獨立行程：音量／網路／電源／輸入法狀態 | `platform-win` |
| `taskbar-state-host` | 0.7k | 獨立行程：ITaskbarList 進度／覆蓋圖示 | `windows` crate |
| `shell-provider-host` | 0.5k | 獨立行程：Shell 右鍵選單／搜尋提供者 | `platform-win` |
| `shell-installer`、`superdesktop-guardian` | 2.6k | 取代 Explorer 為 Shell、登錄檔、守護與回收 | 全部 Windows |

建置方式：`Cargo.toml` 釘 gpui-ce-explorer `54f1339`，`.cargo/config.toml` 把所有來源換成 `vendor/`（離線建置）；`explorer-i18n` 以 `../crates/explorer-i18n` 取自上層 SuperExplorer，所以 SuperDesktop 單獨 clone 時編不起來。

與 SuperExplorer 的介面：

- 解析 SuperExplorer 執行檔（`explorer-bridge::resolver`，Windows 登錄檔／安裝路徑）並以命令列開資料夾、定位檔案（`build_folder_launch`、`build_reveal_launch`）。
- 開始搜尋的檔案結果：執行 SuperExplorer 旁的 `superexplorer-indexed-search.exe`（stdin 查詢字串，stdout JSON 路徑陣列）。SuperExplorer 的這個 helper 在 Linux 是空殼（只有 Windows 實作）。
- 設定與在地化共用 `explorer-i18n`。

## 2. 建置策略

1. **相依**：workspace 加 `gpui_linux`（同一個 gpui-ce rev `54f1339`，`wayland`＋`x11`）。Cargo.lock 只新增 211 個 Linux 套件、不改任何既有版本；新套件補進 `vendor/`（Windows 仍能離線解析整份 lock）。
2. **單獨 clone 可建置**：`scripts/linux/cargo.sh` 包住 cargo——上層不是 SuperExplorer 時，在 `../SuperDesktop-host/se` 放一份 sparse 的 SuperExplorer（只有根 `Cargo.toml` 與 `crates/explorer-i18n`），以 symlink 定址 workspace。
3. **vendor checksum**：repo 裡 30 個 vendored crate 的 `.cargo-checksum.json` 是用 CRLF 工作目錄算的，但 git 存 LF（`vendor/** -text`），全新 clone 會驗證失敗。不改 repo 內容（Windows 現有工作目錄沒問題），`scripts/linux/prepare-vendor.sh` 在 repo 外做一份 hard-link 副本並清掉不符 crate 的逐檔 checksum，`cargo.sh` 用 `--config source.vendored-sources.directory=…` 指過去。（Windows 全新 clone 會遇到同樣問題，列給使用者。）
4. **平台層**：新增 `crates/platform-linux`，公開與 `platform-win` 相同的 `common::<模組>` 路徑與型別。各 crate 的 `Cargo.toml` 改成依目標選相依：

   ```toml
   [target.'cfg(windows)'.dependencies]
   platform-win = { path = "../platform-win" }
   [target.'cfg(target_os = "linux")'.dependencies]
   platform-win = { package = "platform-linux", path = "../platform-linux" }
   ```

   這樣 `platform_win::common::…` 的呼叫點不用改，Windows 程式碼一行都不動；`compile_error!` 改成「非 Windows 且非 Linux」。純資料型別（快照、列舉、錯誤）在 Linux 版逐一鏡像，行為以 Linux 原生能力實作，做不到的回 `Unsupported` 類錯誤並在 UI 上隱藏或停用。
5. **GPUI 平台**：`superdesktop-app` 在 Linux 用 `gpui_linux::current_platform(false)`；直接用到 `gpui_windows`／HWND／`windows` crate 的少數地方（含 examples、tests）以 `cfg(windows)` 包起來。
6. **獨立 host 行程**：`system-status-host`、`notification-area-host`、`shell-provider-host`、`taskbar-state-host` 在 Linux 也建置（執行檔沒有 `.exe`），各自接 Linux 後端；Windows 專屬的 `shell-installer`、`superdesktop-guardian` 在 Linux 編成「不支援」的空殼，app 不會呼叫。

## 3. Windows ↔ Linux 對應表

| 功能 | Windows 作法 | Linux 作法 | GNOME 46 Wayland 的狀況 |
|---|---|---|---|
| GPUI 視窗 | `gpui_windows`（DirectX） | `gpui_linux`（wgpu/Vulkan；X11 與 Wayland） | — |
| 工作列／面板 | AppBar（`SHAppBarMessage`）保留工作區、置頂 | **X11**：`_NET_WM_WINDOW_TYPE_DOCK`＋`_NET_WM_STRUT_PARTIAL`、`_NET_WM_STATE_ABOVE/STICKY/SKIP_TASKBAR`（以 x11rb 設在 GPUI 視窗上）。**Wayland（有 layer-shell 的合成器：KDE、sway、Hyprland）**：`zwlr_layer_shell_v1` 錨定底邊＋exclusive zone | mutter 不提供 layer-shell，Wayland 原生視窗也無法自訂位置 → 在 GNOME Wayland 以 **XWayland（X11 後端）** 執行 SuperDesktop，mutter 對 Xwayland 的 dock 視窗照樣保留工作區。啟動器自動判斷（沒有 layer-shell 就去掉 `WAYLAND_DISPLAY`） |
| 開始選單、系統面板、各種彈出視窗 | `WindowKind::PopUp`（絕對定位） | X11 override-redirect（GPUI `PopUp`）；layer-shell 合成器用 overlay 層 | 同上，走 XWayland |
| 桌面（圖示、桌布） | 取代 Explorer 桌面視窗 | X11 `_NET_WM_WINDOW_TYPE_DESKTOP`；layer-shell 的 background 層 | GNOME 46 本身不畫桌面圖示，XWayland 桌面視窗可用；預設不搶（避免與 DING 擴充衝突），設定可開 |
| 視窗清單、切換、最小化、關閉 | `EnumWindows`＋ShellHook、`SetForegroundWindow` | **X11**：EWMH `_NET_CLIENT_LIST`、`_NET_ACTIVE_WINDOW`、`_NET_WM_NAME`、`_NET_WM_ICON`、`_NET_WM_STATE`、`_NET_CLOSE_WINDOW`、`WM_CHANGE_STATE`（client message）；**wlroots／KDE**：`zwlr_foreign_toplevel_manager_v1` | mutter 不提供 foreign-toplevel；Xwayland 的 EWMH 只看得到 X11 應用。**替代**：附一個 GNOME Shell 擴充（`superdesktop-windows@damody.github.io`）以 D-Bus 匯出視窗清單與動作（啟用、最小化、關閉），app 偵測到就用它 |
| 視窗縮圖預覽 | DWM thumbnail | X11：`XGetImage`（XComposite 名稱像素圖）縮小 | GNOME Wayland 原生視窗不能擷取（需 portal 互動同意）→ 只顯示圖示與標題 |
| 應用程式清單、開始搜尋 | 開始功能表捷徑、AppX 封裝 | XDG `.desktop`（`$XDG_DATA_DIRS/applications`、Flatpak／Snap 匯出目錄），`Exec` 欄位碼展開後啟動（`gio launch` 相容語意），圖示走 icon theme | — |
| 檔案搜尋（開始搜尋） | SuperExplorer `superexplorer-indexed-search.exe` | 有 SuperExplorer 的 Linux helper 就用；沒有則 `plocate`／`locate`；再沒有就只搜 XDG 使用者目錄（有深度與時限） | — |
| 已知資料夾 | Known Folder API | `xdg-user-dirs`（`~/.config/user-dirs.dirs`） | — |
| 開檔、開啟方式、設定頁 | `ShellExecuteEx`、`ms-settings:` | `gio open`／`xdg-open`；設定頁對應 `gnome-control-center <面板>`（沒有就 `xdg-open settings://`，再不行顯示不支援） | — |
| 通知區（tray） | NotifyIcon 相容層（host 行程） | **StatusNotifierItem**：host 行程實作 `org.kde.StatusNotifierWatcher`（若已有 watcher 就當 host 註冊），讀 `org.kde.StatusNotifierItem` 屬性（圖示像素、標題、ToolTip），點擊呼叫 `Activate`／`ContextMenu`／`SecondaryActivate`；選單走 `com.canonical.dbusmenu` | GNOME 沒有內建 watcher（要 AppIndicator 擴充）；我們的 host 自己當 watcher，所以 tray 應用可以註冊上來 |
| 通知（toast）與通知中心 | WinRT `UserNotificationListener` | host 行程擁有 `org.freedesktop.Notifications` 名稱時直接收；名稱已被佔用（GNOME Shell）時改用 D-Bus monitor（`BecomeMonitor`）旁聽 `Notify`，通知中心只讀 | GNOME Shell 擁有通知名稱且不允許別人接手 → 旁聽模式：能列出、能清除自己的清單，無法代替 GNOME 顯示或叫用動作 |
| 音量 | Core Audio（`IAudioEndpointVolume`） | PipeWire／PulseAudio：`wpctl`（優先）或 `pactl` 取得／設定預設 sink 音量與靜音；變化以輪詢（500 ms，與現有 host 節奏相同） | — |
| 網路 | NLM、WLAN API | NetworkManager D-Bus（`org.freedesktop.NetworkManager`）：連線狀態、主要連線類型、Wi-Fi 強度、開關 Wi-Fi；沒有 NM 時讀 `/sys/class/net` | — |
| 電源／電池 | `GetSystemPowerStatus` | UPower D-Bus `DisplayDevice`；沒有 UPower 就讀 `/sys/class/power_supply` | — |
| 登出／重新開機／關機 | `ExitWindowsEx` | `org.gnome.SessionManager`（Logout/Reboot/Shutdown，會有 GNOME 自己的確認），否則 `systemctl reboot/poweroff`、`loginctl terminate-session` | — |
| 輸入法指示 | TSF profiles | IBus（`ibus engine`）或 fcitx5（`fcitx5-remote -n`）；切換用同一工具 | GNOME 用 IBus 時輸入法指示由 GNOME 顯示；我們只顯示目前引擎 |
| 時鐘、地區格式 | `GetLocalTime`、`GetUserDefaultLocaleName` | `libc::localtime_r`、`LC_TIME`／`LANG` | — |
| 系統效能、行程記憶體 | PDH、`ProcessStatus` | `/proc/stat`、`/proc/meminfo`、`/proc/<pid>/status`、`/proc/diskstats`、`/proc/net/dev` | — |
| 磁碟用量 | `GetDiskFreeSpaceEx` | `statvfs` 掛載點（`/proc/self/mounts`，過濾虛擬檔案系統） | — |
| 虛擬桌面、工作檢視 | `IVirtualDesktopManager` | X11 `_NET_NUMBER_OF_DESKTOPS`、`_NET_CURRENT_DESKTOP`、`_NET_WM_DESKTOP`（client message 切換與搬移） | GNOME 預設動態工作區；Xwayland 下 EWMH 工作區由 mutter 提供，切換可用；Wayland 原生視窗的搬移要靠擴充 |
| 全域熱鍵（Win 鍵開始、Win+E、Win+Shift+S） | 低階鍵盤 hook | X11：`XGrabKey`（Super 組合）；另提供 `superdesktop-app --toggle-start`、`--open-explorer` 命令列 IPC（Unix socket）讓桌面環境綁定快捷鍵 | Wayland 不允許全域抓鍵；GNOME 用 `gsettings` 自訂快捷鍵呼叫上述命令（設定頁提供「註冊快捷鍵」） |
| 螢幕擷取（Win+Shift+S） | Snipping overlay | `gnome-screenshot -a`／xdg-desktop-portal Screenshot | portal 會跳 GNOME 自己的 UI |
| 圖示 | `SHGetFileInfo`、`IShellItemImageFactory` | freedesktop icon theme（`.desktop` 的 `Icon`、MIME 類型圖示），PNG／SVG（resvg，vendor 已有）點陣化 | — |
| 桌面檔案操作、資源回收筒 | `IFileOperation` | `std::fs`＋freedesktop Trash 規格（`~/.local/share/Trash`）；權限不足時回報錯誤 | — |
| 主題（深淺色） | 登錄檔 `AppsUseLightTheme` | `org.freedesktop.portal.Settings` `color-scheme`，沒有 portal 就讀 `gsettings org.gnome.desktop.interface color-scheme` | — |
| 設定檔位置 | `%LOCALAPPDATA%` | `$XDG_CONFIG_HOME/superdesktop`（`~/.config/superdesktop`） | — |
| 單一執行個體／擁有者鎖 | 具名 mutex | `$XDG_RUNTIME_DIR/superdesktop/owner.lock`（`flock`） | — |
| Shell 取代、Explorer 回收、守護、提權 | 改 Winlogon Shell 登錄檔、guardian | **不取代桌面環境**：以 XDG autostart（`~/.config/autostart/superdesktop.desktop`）在登入後啟動；面板與 GNOME 頂列並存。這幾個 crate 在 Linux 編成空殼 | 不適用 |
| 工作列進度／覆蓋圖示（taskbar-state-host） | `ITaskbarList3` 攔截 | `com.canonical.Unity.LauncherEntry` D-Bus 訊號（`progress`、`count`、`urgent`；Chrome、Firefox、Nautilus 等會送） | — |
| Jump list | `ICustomDestinationList` | `.desktop` 的 `Actions=`（桌面動作） | — |
| 開機自動啟動 | 登錄檔 Run | XDG autostart | — |
| 封裝 | `.msix`／zip | tarball＋`.desktop`＋autostart 範本（與 SuperExplorer 相同作法） | — |

## 4. 分期

每期：實作 → `scripts/linux/cargo.sh check --workspace --all-targets`（Linux）＋`--target x86_64-pc-windows-msvc`（Windows 編譯檢查）→ 測試 → 報告 `docs/linux/P<n>_REPORT.md` → 合進 master 推送。

| 期 | 內容 | 驗收 |
|---|---|---|
| **P0 建置** | gpui_linux 相依與 vendor、`scripts/linux/cargo.sh`、`platform-linux` 骨架（鏡像 API，先回 Unsupported）、各 crate 的目標相依與 `cfg`、Linux host 執行檔、app 在 Linux 用 gpui_linux | Linux `check --workspace --all-targets` 零 error；Windows target check 結果與基準相同；現有可跨平台的測試在 Linux 通過 |
| **P1 面板開窗** | 監視器拓撲（X11 RandR／GPUI displays）、工作列 dock 視窗（X11 strut；layer-shell 合成器另走 layer-shell）、彈出視窗定位、XWayland 自動切換、設定檔路徑與擁有者鎖、時鐘 | headless GNOME（Wayland，經 XWayland）與 X11 下工作列在底部顯示、工作區被保留（最大化視窗不蓋到）、截圖 |
| **P2 開始選單與應用程式搜尋** | `.desktop` 掃描、圖示、啟動、已知資料夾、檔案搜尋（helper／plocate／XDG 目錄）、釘選、電源動作 | 單元測試（解析、Exec 展開、搜尋排序）；實機開始選單打字搜尋並啟動應用程式、截圖 |
| **P3 視窗清單與切換** | EWMH 視窗清單、圖示、動作（啟用、最小化、還原、最大化、關閉）、Alt-Tab、虛擬桌面／工作檢視；GNOME Shell 擴充 D-Bus 後端 | 單元測試（EWMH 解析）；實機開兩個應用程式，工作列出現並可切換、最小化、關閉 |
| **P4 系統狀態與通知** | system-status-host Linux 後端（音量、網路、電源、輸入法）、notification-area-host（SNI watcher／host、通知旁聽）、taskbar-state-host（Unity LauncherEntry） | 單元測試（D-Bus 回應解析、輸出剖析）；實機系統面板顯示真實音量／網路／電池，tray 應用出現 |
| **P5 桌面、效能與其他** | 桌面圖示與檔案操作、垃圾桶、系統效能、磁碟用量、主題、熱鍵 IPC、Explorer 橋接（SuperExplorer Linux 執行檔解析與資料夾交接） | 單元測試；實機截圖 |
| **P6 收尾** | release 建置、封裝（tarball、`.desktop`、autostart）、Wayland 與 X11 冒煙、`docs/linux/LINUX_HANDOFF.md` | 完成條件見第 6 節 |

## 5. 已知限制（GNOME Wayland）

1. **沒有 layer-shell、沒有 foreign-toplevel、不能自訂視窗位置、不能抓全域鍵**：mutter 刻意不實作。SuperDesktop 在 GNOME Wayland 走 XWayland；Wayland 原生視窗的清單與動作只能透過附帶的 GNOME Shell 擴充。沒裝擴充時工作列只看得到 X11 應用程式，並在 UI 上提示。
2. **通知**：GNOME Shell 擁有 `org.freedesktop.Notifications`，只能旁聽，無法接手顯示。
3. **視窗預覽**：Wayland 原生視窗不能無互動擷取，只顯示圖示＋標題。
4. **不取代 GNOME Shell**：Linux 上 SuperDesktop 是並存的面板／啟動器，不做「接管 Shell」與 Explorer 回收那一套。
5. GNOME 頂列與 Dash 仍存在；可在設定中說明如何以擴充隱藏，但不自動修改使用者的 GNOME 設定。

## 6. 完成條件

- `scripts/linux/cargo.sh check --workspace --all-targets` 在 Linux 零 error；Windows target `check` 不比基準多出 error。
- Linux 可跑的測試全過。
- release `superdesktop-app` 在這台 Ubuntu 的 Wayland（headless GNOME Shell，經 XWayland）與 X11 啟動並顯示：工作列／面板、開始選單與應用程式搜尋、視窗清單與切換；其餘依第 3 節逐項完成或註明原因。
- 計畫、各期報告（`docs/linux/P*_REPORT.md`）與交接（`docs/linux/LINUX_HANDOFF.md`）在 master。

## 7. 決策紀錄

| # | 決策 | 理由 |
|---|---|---|
| D1 | `platform-win` 在 Linux 上 `pub use platform_linux::common`（Cargo 相依改名不可行：同名相依在不同 target 不能指向不同路徑） | 呼叫點零改動、Windows 程式碼不動；缺點是名稱誤導，在 crate 文件說明 |
| D2 | GNOME Wayland 走 XWayland | mutter 沒有 layer-shell 與定位能力，原生 Wayland 下面板無法固定在底部 |
| D3 | vendor 補 Linux 套件並提交 | 維持 repo 離線建置的作法；Windows 解析同一份 lock 也需要這些套件存在 |
| D4 | vendor checksum 不改 repo，Linux 用外部副本 | 避免動到使用者 Windows 工作目錄正在用的檔案 |
| D5 | 不做 Shell 接管 | Linux 桌面環境不能被應用程式安全取代；改用 autostart 並存 |
