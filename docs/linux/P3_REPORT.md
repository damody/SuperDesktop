# P3 報告：視窗清單與切換（2026-12-20）

## 結論

工作列的視窗清單與切換，在 GNOME on X11 與 GNOME Wayland 都已實機通過，涵蓋兩種視窗：

| 視窗種類 | 取得方式 | 驗證環境 |
|---|---|---|
| **X11 視窗** | EWMH | X11、Wayland（XWayland） |
| **原生 Wayland 視窗** | 新的 GNOME Shell 擴充 | GNOME Wayland |

每一步都以 `_NET_ACTIVE_WINDOW`／`_NET_WM_STATE` 或擴充回報的狀態確認：

| 步驟 | X11 視窗 | 原生 Wayland 視窗 |
|---|---|---|
| 開兩個視窗，工作列出現兩個按鈕 | ✅（xclock、xeyes） | ✅（GTK4 測試視窗） |
| 點非作用中的按鈕 → 啟用 | ✅ `FOCUSED` | ✅ `focused=true` |
| 再點一次 → 最小化 | ✅ `_NET_WM_STATE_HIDDEN` | ✅ `minimized=true` |
| 第三次 → 還原並啟用 | ✅ | ✅ |
| Alt+Tab（`--shell-action alt-tab-forward`／`alt-tab-commit`）→ 切到另一個視窗 | ✅ | ✅ |
| 右鍵按鈕 → jump list（最小化／最大化／關閉） | ✅ | ✅（同應用程式成組，顯示「Close all windows」） |
| jump list 關閉 → 視窗消失 | ✅（離開 `_NET_CLIENT_LIST`） | ✅（行程結束） |
| 懸停預覽卡片、工作列右鍵選單 | ✅ | ✅ |

| X11：Alt+Tab 與懸停預覽 | X11：jump list |
|---|---|
| ![](img/p3-x11-05-alt-tab-open.png) | ![](img/p3-x11-07-context-menu-b.png) |

GNOME Wayland 原生視窗的工作列與 jump list：

![](img/p3-wayland-native-taskbar.png) ![](img/p3-wayland-native-jump-list.png)

測試：Linux 497 通過、0 失敗；Windows target check 0 error。

## 新增：GNOME Shell 擴充 `superdesktop-windows@damody.github.io`

位置：`crates/platform-linux/gnome-extension/`，相容 GNOME 45–48。

**為什麼需要**：mutter 沒有 foreign-toplevel 協定，GNOME Wayland 上的原生 Wayland 視窗，其他程式完全看不到。

**做法**：擴充在 session bus 上匯出 `io.github.damody.SuperDesktop.Windows1`：

- `List`：依最近使用順序，回傳 id、標題、WM_CLASS、desktop app id、pid、X11 視窗 id、最小化、焦點、略過工作列、需要注意、全螢幕、工作區、外框。
- 動作：`Activate`（會一併切換工作區）、`Minimize`、`Unminimize`、`Maximize`、`Unmaximize`、`Close`。
- `Changed` 訊號。

**Rust 端**（`platform-linux/src/gnome_windows.rs`）：

- 擴充不在時，5 秒內不再詢問。
- 只把 X11 視窗 id 為 0 的項目（也就是原生 Wayland 視窗）併入工作列清單；X11 視窗仍走 EWMH，所以不會重複。
- 識別 id 放在 2⁴⁰ 以上，與 32 位元的 X11 視窗 id 分開。
- 動作、所在螢幕、需要注意、全螢幕偵測，都依 id 分流到擴充。
- 應用程式身分依序取：擴充回報的 desktop app id（WindowTracker 的 `window:N` 替代 id 會被略過）→ 啟動紀錄 → `wayland-app:<id>`。

**安裝方式**：把資料夾複製到 `~/.local/share/gnome-shell/extensions/` 後啟用（`gnome-extensions enable superdesktop-windows@damody.github.io`）。在 Wayland 上要重新登入才會生效。P6 會加入安裝腳本。

## 測試情境

| 腳本 | 內容 |
|---|---|
| `scripts/linux/smoke-windows.sh` | X11 視窗：xclock 與 xeyes，用 xdotool 點擊工作列 |
| `scripts/linux/smoke-wayland-windows.sh` | 原生 Wayland 視窗：`tools/fixture-window.js`（gjs＋GTK4），需要 `SD_GNOME_EXTENSION` |
| `headless-session.sh` | 新增 `SD_GNOME_EXTENSION=<dir>`，在隔離的 `XDG_DATA_HOME` 安裝擴充，並以 gsettings 啟用 |

## 已知限制

- **縮圖預覽顯示「Preview unavailable」**：Windows 由 DWM 把縮圖直接合成進我們的視窗；X11 若要做到同樣效果，必須用 XComposite＋XRender 畫進 gpui 的 wgpu 視窗，會與 gpui 的繪製互相覆蓋。原生 Wayland 視窗則根本無法在沒有使用者互動的情況下擷取。因此預覽卡只顯示標題。
- **GNOME Wayland 沒裝擴充時**，工作列只看得到 X11（XWayland）應用程式。目前沒有在 UI 上提示，因為那需要改共用的 taskbar-ui；交接文件會說明。
- **最小化後焦點移到 SuperDesktop 的桌面視窗**：桌面視窗類型是 DESKTOP，而 GNOME 會把焦點交給它。Windows 則是交給下一個視窗。不影響操作。
- 沒有 desktop entry 的程式（例如 gjs 測試視窗、xeyes）會顯示預設圖示；X11 程式若有 `_NET_WM_ICON`，則使用它的圖示。

## 下一期（P4）

系統狀態與通知：

- 在 host 上用真實的音量、網路與電池驗證 system-status-host
- tray（SNI）應用程式出現在通知區
- 通知旁聽與 LauncherEntry 進度
