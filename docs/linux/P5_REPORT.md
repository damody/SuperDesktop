# P5 報告：桌面、垃圾桶、系統效能與 Explorer 橋接（2026-12-20）

## 結論

| 功能 | 後端 | 驗證 |
|---|---|---|
| 桌面圖示 | `~/Desktop`（XDG 桌面資料夾） | ✅ 隔離會話裡列出資料夾、兩個檔案與 SuperExplorer 捷徑 |
| 右鍵選單 | shell-provider-host 的選單（與 Windows 相同） | ✅ 開啟／重新命名／刪除／內容 |
| 刪除到垃圾桶 | `gio trash`（freedesktop Trash，可從「檔案」還原） | ✅ `report.md` 進到 `$XDG_DATA_HOME/Trash/files`，`.trashinfo` 記錄原路徑 |
| 重新命名 | 本機檔案系統（與 Windows 共用的名稱檢查） | ✅ 點選圖示後按 F2，輸入新名稱再按 Enter，`note.txt` 變成 `renamed.txt` |
| 雙擊開資料夾 | explorer-bridge → SuperExplorer（Linux 執行檔） | ✅ SuperExplorer 在 `~/Desktop/Docs` 開啟，視窗 `WM_CLASS superexplorer` |
| 系統效能：概觀 | `/proc/stat`、`/proc/meminfo` | ✅ CPU、記憶體、處理程序數都是真實數值 |
| 系統效能：處理程序記憶體 | `/proc/<pid>/status`＋`/proc/<pid>/exe` | ✅ 列出 SuperExplorer、superdesktop-app 與三個 host |
| 系統效能：磁碟用量 | `statvfs` 掛載點 | ✅ `/` 與 `/data`，可用 SuperExplorer 開啟 |
| 主題（高對比） | `gsettings monitor`（P4） | ✅ 單元測試；沿用 P4 |
| 熱鍵 IPC | `superdesktop-app --shell-action <name>`（P3） | ✅ 沿用 P3 |

| 右鍵選單 | 重新命名後 | 雙擊 Docs 開啟 SuperExplorer |
|---|---|---|
| ![](img/p5-x11-context-menu.png) | ![](img/p5-x11-renamed.png) | ![](img/p5-x11-folder-opened.png) |

| 系統效能 | 處理程序記憶體 | 磁碟用量 |
|---|---|---|
| ![](img/p5-x11-performance.png) | ![](img/p5-x11-process-memory.png) | ![](img/p5-x11-disk-usage.png) |

**執行方式**：

```bash
SUPEREXPLORER_PATH=<SuperExplorer 執行檔> scripts/linux/headless-session.sh x11 scripts/linux/smoke-desktop.sh <out>
```

前半段以 `SUPERDESKTOP_VERIFICATION_SURFACE=desktop` 驗證檔案操作，後半段以 `--shell` 驗證開資料夾與系統效能。結果寫在 `<out>/result.txt`，內容包括桌面檔案、垃圾桶與 SuperExplorer 視窗。

## 本期修改的產品程式

### desktop-ui `view.rs`（只在非 Windows 生效）

1. **按下圖示時，把鍵盤焦點交給圖示。**
   - 原因：圖示的 mouse-down 呼叫 `stop_propagation`。GPUI 的冒泡階段會反序執行監聽器，所以 GPUI 內建的「按下時取得焦點」永遠不會執行。結果圖示拿不到焦點，F2、Delete 以及重新命名時的輸入，都送不到圖示的 `on_key_down`。
   - 作法：每個圖示有自己的 `FocusHandle`，在 mouse-down 裡先 `window.focus` 再停止傳遞。從選單選「重新命名」時，也把焦點移到該圖示。
2. **右鍵選單項目的 mouse-down 停止傳遞。**
   - 原因：根節點的 mouse-down 會清掉 `context_menu`，而且它在選單項目的 click 之前執行。所以只要選單項目底下不是另一個圖示（圖示會擋下事件），點了就沒有反應。

### 系統效能的處理程序清單

3. **`platform-linux` 改用 `/proc/<pid>/exe` 的檔名當處理程序名稱。** `status` 的 `Name:` 最多只有 15 個字元，例如 `notification-ar`。
4. **`taskbar-ui/process_memory_view.rs` 的過濾清單改成「主檔名＋`EXE_SUFFIX`」。**
   - 在 Windows 上，比對的字串與原本完全相同。
   - 測試改用同一套規則。
5. **PID 欄寬**：Windows 仍是 58px；其他平台是 72px，因為 Linux 的 PID 可以有 7 位數。

## 共用程式的 bug（Windows 很可能也會發生，請在 Windows 確認）

上面第 1、2 點用 `cfg!(windows)` 隔開，Windows 行為沒有變。但原因出在共用的 GPUI 事件順序，Windows 應該有一樣的問題：

- 點選桌面圖示後按 F2 或 Delete 沒有反應。
- 右鍵選單「刪除」「內容」等項目，若底下沒有其他圖示，點了沒有反應。

如果在 Windows 上確認有這兩個問題，可以直接拿掉 `view.rs` 裡的這兩個 `cfg!(windows)` 判斷。

另外，重新命名欄位不支援 Ctrl+A 全選；`on_key_down` 會忽略 Ctrl 組合鍵，兩個平台都一樣。

## 已知限制

- 正式 shell 模式（`--shell`）的桌面在 Linux 是 `_NET_WM_WINDOW_TYPE_DESKTOP` 視窗，並且照共用程式的設定，不搶鍵盤焦點（`interactive` 為 false，Windows 也一樣）。因此 F2／Delete 只在驗證模式下測試；右鍵選單在兩種模式都可以用。
- 驗證模式的桌面視窗是 override-redirect，不受視窗管理員管理，所以情境腳本用 `xdotool windowfocus` 交給它焦點。正式 shell 模式不需要這一步。

## 下一期（P6）

- release 建置與封裝：tarball、`.desktop`、autostart。
- GNOME 擴充安裝腳本。
- 在 Wayland 與 X11 做最終冒煙。
- `docs/linux/LINUX_HANDOFF.md`。
