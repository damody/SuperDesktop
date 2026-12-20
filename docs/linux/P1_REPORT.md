# P1 報告：在 GNOME（Wayland 與 X11）開出桌面、工作列與開始選單（2026-12-20）

## 結論

release 版 `superdesktop-app` 已在隔離的 headless GNOME 46 中，以 shell 模式在兩種環境啟動成功：

- **GNOME Wayland**：由 mutter 的 XWayland 執行，與實際 GNOME Wayland 工作階段相同。
- **GNOME on X11**：以 rootful Xwayland 搭配 `gnome-shell --x11` 當視窗管理員。

兩種環境都正確顯示以下三項：

| 項目 | 驗證結果 |
|---|---|
| 桌面 | `_NET_WM_WINDOW_TYPE_DESKTOP`，全螢幕，桌面圖示正常 |
| 工作列 | `_NET_WM_WINDOW_TYPE_DOCK`，帶 `_NET_WM_STRUT_PARTIAL`（底部 80px） |
| 開始選單 | 用 `superdesktop-app --shell-action toggle-start` 開啟，見下方說明 |

- **工作列**：GNOME 依 strut 縮小 `_NET_WORKAREA`（Wayland：`0,32,1600,788`）；開始鈕、系統匣、Wi-Fi、音量、輸入法、時鐘與日期都正常。
- **開始選單**：列出真實的 desktop entry 應用程式，圖示來自主題，分類正常；第一次繪製約 32–39ms。

| GNOME on X11：開始選單 | GNOME Wayland：開始選單 |
|---|---|
| ![](img/p1-x11-start.png) | ![](img/p1-wayland-start.png) |

工作列（GNOME Wayland）：![](img/p1-wayland-taskbar.png)

測試：Linux 492 通過、0 失敗；Windows target check 0 error，warning 與先前基準相同。

## 修正的問題

1. **所有視窗都開在 headless client 上，畫面空白。** workspace 的 `gpui` 關掉了預設 feature，因此 `gpui::guess_compositor()` 永遠回傳 Headless。
   - 修正：在 `superdesktop-app` 的 Linux 相依中啟用 `gpui` 的 `wayland`、`x11` feature。只影響 Linux。
2. **宿主程式找不到。** `system-status-host`、`shell-provider-host`、`notification-area-host`、`taskbar-state-host`、SuperExplorer 與 reveal helper 的路徑都寫死了 `.exe`。
   - 修正：改為 `format!("…{}", EXE_SUFFIX)`，在 Windows 上產生的檔名不變。
3. **系統狀態每隔幾秒顯示「provider-snapshot-lost」。** app 每次快照只等 250ms，但 Linux 的快照要逐一呼叫 nmcli、wpctl 與輸入法工具，約需 500ms。
   - 修正：platform-linux 改由背景執行緒每秒更新快取，快照直接讀快取。音量、Wi-Fi、輸入法等操作成功後會立刻喚醒更新。
4. **`--shell-action toggle-start` 沒有反應。** Linux 的 `request()` 誤用了「啟動器快捷鍵」開關；Windows 只在 Alt+Space 這個按鍵時才檢查它。
   - 修正：拿掉這個檢查。從命令列或桌面環境快捷鍵送來的動作屬於明確要求。
5. **`reconcile_owned_taskbar_visibility` 回傳值的語意與 Windows 相反。** Windows 回傳 `Some(hidden)`，Linux 原本回傳 `Some(visible)`，導致 trace 誤報「fullscreen-hidden」。
6. **工作列右上角出現深灰實心方塊，蓋住時鐘。** 網路與音量按鈕裡有一段 `text_size(px(0.))` 的隱藏文字，用來提供無障礙名稱；gpui 在 Linux 的文字系統會把 0 號字畫成實心矩形。
   - 修正：taskbar-ui 新增 `hide_label_text()`。Windows 照舊使用 0 號字；Linux 改用透明的 1px 字。

## 測試環境與工具（都在隔離的 `HOME`、`XDG_*` 與 session bus 中執行）

| 工具 | 用途 |
|---|---|
| `scripts/linux/headless-session.sh wayland\|wayland-native\|x11 <cmd>` | 建立 headless GNOME 工作階段；結束時停掉自己的整個行程群組，並有逾時保護（`SD_SESSION_TIMEOUT`） |
| `scripts/linux/smoke.sh <out>` | 以 `--verification-capture-ms` 加 `--shell` 啟動 app；收集視窗清單、EWMH 屬性、work area 與各視窗的 xwd 截圖；可用 `SD_SMOKE_ACTIONS` 依序送出 `--shell-action` |
| `scripts/linux/tools/fake-systemd` | 給 headless GNOME Wayland 用：mutter 要等 systemd 啟動 `gnome-session-x11-services-ready.target` 後，才會完成 XWayland 設定，而隔離的 bus 上沒有 systemd。這個替身會讓每個 StartUnit 立即完成 |
| `scripts/linux/tools/xwd2png` | 把 xwd 截圖轉成 PNG，也可以裁切與放大 |

兩個工具都用 `scripts/linux/tools/build.sh` 從 vendor 建置。

## 已知限制與觀察

- **原生 Wayland 後端（`SUPERDESKTOP_BACKEND=wayland`）無法使用**：沒有 X11 時，螢幕列舉等功能都不可用（`monitor-display-unavailable`）。
  - GNOME Wayland 一定有 XWayland，而 GNOME 不支援 layer-shell，也不讓程式自訂視窗位置，所以預設改走 XWayland。這是計畫中的設計。
  - 純 Wayland 且沒有 XWayland 的合成器不在支援範圍內。
- **SuperExplorer 圖示顯示為預設方塊**：隔離環境裡沒有安裝 SuperExplorer（`superexplorer:icon-unavailable`）。
- **GNOME 自己的頂列與 dash 仍然存在**：Linux 不取代桌面 Shell。
  - GNOME on X11 下 work area 的頂端是 64；Wayland 下是 32。

## 下一期（P2，依計畫：開始選單搜尋與啟動；視窗清單是 P3）

在工作階段裡開幾個一般應用程式視窗，驗證：

- 工作列視窗清單、切換、最小化／還原、關閉
- Alt+Tab 對應的 `--shell-action alt-tab-*`
- 開始選單搜尋與啟動應用程式
- 釘選
