# P2 報告：開始選單搜尋與啟動應用程式（2026-12-20）

## 結論

在隔離的 headless GNOME 中，兩種環境都驗證通過：

- **GNOME Wayland**（經 XWayland）
- **GNOME on X11**

開始選單的完整流程都正常：開啟 → 鍵盤輸入搜尋 → 顯示結果 → 按 Enter 啟動 → 應用程式視窗出現。新開的視窗會立刻出現在工作列；按鈕的名稱與圖示取自啟動時用的 desktop entry。

| 搜尋「smoke clock」 | 啟動後 |
|---|---|
| ![](img/p2-x11-search.png) | ![](img/p2-x11-launched.png) |

GNOME Wayland 的工作列：![](img/p2-wayland-taskbar-task.png)

- 執行：`scripts/linux/headless-session.sh x11|wayland scripts/linux/smoke-start-search.sh <out> [query]`
  - 腳本會在隔離的 `XDG_DATA_HOME` 放一個測試用 desktop entry「Smoke Clock」（`Exec=xclock`）。
  - 腳本會記錄新出現的行程與其 `WAYLAND_DISPLAY`、`_NET_CLIENT_LIST`，以及 trace（`start:activation-succeeded`）。
- 用真實資料搜尋「calcu」時，會找到系統的 Calculator（說明為「Perform arithmetic…」），Enter 後 `gnome-calculator` 行程隨即啟動。
  - 但 GTK 應用程式在這個 headless 環境開不出視窗（直接執行也一樣，因為 D-Bus／portal 不完整），所以改用 X11 的 xclock 驗證「視窗出現」這一段。
- 測試：Linux 496 通過、0 失敗；Windows target check 0 error，warning 與基準相同。

## 修正與新增

1. **開始選單拿不到鍵盤焦點。** X11 只能把焦點交給已 map 的視窗，但 gpui 是在 pop-up 視窗 map 之前就呼叫 `activate_window()`。
   - 修正：在 Linux 上，開始選單開好後再呼叫一次 `activate_window()`（`surface_runtime.rs`，`#[cfg(target_os = "linux")]`）。
2. **從開始選單啟動的程式被迫跑在 XWayland 上。** 在 GNOME Wayland 下，SuperDesktop 為了走 XWayland，移除了自己的 `WAYLAND_DISPLAY`，而子行程會繼承這個環境。
   - 修正：移除前先把原值存進 `SUPERDESKTOP_SESSION_WAYLAND_DISPLAY`，啟動任何有介面的程式時再還原。適用範圍：
     - platform-linux 的 `util::gui_command`，涵蓋 desktop entry、`gio`、工作管理員、截圖工具、確認對話框。
     - explorer-bridge 啟動 SuperExplorer（`#[cfg(target_os = "linux")]`）。
   - 實測：GNOME Wayland 下新啟動的程式拿到 `WAYLAND_DISPLAY=wayland-0`。
3. **工作列按鈕的應用程式身分改用啟動紀錄。** 如果視窗所屬行程的 `GIO_LAUNCHED_DESKTOP_FILE` 屬於它自己（`_PID` 等於它本身，是 GIO 的作法；或等於它的父行程，是 SuperDesktop 的作法），就採用那個 desktop entry。
   - 這樣即使視窗沒有 `_NET_WM_ICON`、`WM_CLASS` 也對應不到 desktop entry，按鈕仍能顯示正確的圖示，並與釘選項目合併。
   - 有單元測試，涵蓋子行程與繼承的情況。
4. **測試環境的兩個問題：**
   - GNOME 46 啟動後停在「總覽」並占住鍵盤。`headless-session.sh` 改為先用 D-Bus 設定 `OverviewActive=false`。真實桌面登入後一般停在工作區，不受影響。
   - X11 模式加上 `GDK_BACKEND=x11` 與 `QT_QPA_PLATFORM=xcb`，避免 GTK4 自行連到合成器的 `wayland-0`。也會清掉中斷的會話留下的 `wayland-0` socket。

## 已有、本期沒有再改動的部分（P0 已實作，並有單元測試）

- Desktop Entry 解析：本地化名稱、`NoDisplay`／`Hidden`／`OnlyShowIn`／`NotShowIn`、`TryExec`、`Terminal`、actions。
- `Exec` 欄位碼展開。
- 應用程式搜尋比對：名稱、GenericName、Keywords、執行檔名。
- 檔案搜尋：XDG 使用者目錄，或 plocate／locate。
- 設定搜尋：對應到 `gnome-control-center` 面板。
- 釘選：可釘選的副檔名在 Linux 上是 `.desktop`。
- 電源動作：GNOME SessionManager，退而使用 systemctl／loginctl，執行前會先確認。

## 已知限制

- 電源動作、檔案搜尋結果與 `gnome-control-center` 面板，在 headless 環境沒有實機截圖。原因分別是：會真的登出或關機、測試 HOME 沒有檔案、控制中心在這個環境開不起來。

## 下一期（P3）

視窗清單與切換，在工作列上操作：

- 啟用、最小化／還原、關閉
- Alt+Tab（`--shell-action alt-tab-forward`）
- 工作檢視與虛擬桌面

另外評估 GNOME Shell 擴充的 D-Bus 後端，用來列出 Wayland 原生視窗。
