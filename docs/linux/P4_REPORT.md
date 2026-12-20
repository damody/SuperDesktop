# P4 報告：系統狀態、系統匣、通知與工作列進度（2026-12-20）

## 結論

| 功能 | 後端 | 驗證 |
|---|---|---|
| 網路與 Wi-Fi | NetworkManager（`nmcli`） | ✅ 隔離會話中的面板列出真實 Wi-Fi，可連線／中斷，有設定入口 |
| 電源 | `/sys/class/power_supply` | ✅ 面板顯示「Battery 98% · Plugged in」，是真實數值 |
| 音量 | PipeWire（`wpctl`），退而用 PulseAudio | ✅ 本機讀取：0%、靜音，與 `wpctl get-volume` 一致。隔離會話沒有 PipeWire，所以顯示「Volume unavailable」 |
| 輸入法 | fcitx5，退而用 IBus 加 gsettings | ✅ 本機讀取：目前是嘸蝦米（`input:linux:boshiamy`），有可切換的清單 |
| 系統匣 | StatusNotifierItem | ✅ 測試項目以真實圖示出現在通知區；點擊後項目收到 `Activate(1340, 828)` |
| 通知 | 旁聽 `org.freedesktop.Notifications` | ✅ `notify-send` 與 fcitx 發出的通知都出現在通知中心 |
| 工作列進度／提醒 | Unity LauncherEntry → taskbar-state-host | ✅ 送出 `progress 0.6`，對應的工作列按鈕出現約六成的綠色進度 |
| 時鐘與日曆 | 本機時區（`Asia/Taipei`） | ✅（zh-TW）；英文語系見下方「共用程式的 bug」 |

**系統匣的實際情況**：Ubuntu 的 AppIndicator 擴充已經提供 StatusNotifierWatcher，所以我們的 host 以 host 身分接上；沒有 watcher 時，host 會自己擔任 watcher（P0 已實作，並有測試）。

**通知的實際情況**：GNOME Shell 持有這個 D-Bus 名稱，所以 SuperDesktop 以 BecomeMonitor 旁聽，畫面上的通知仍由 GNOME 顯示。這符合計畫的限制。

| 系統匣、進度、時鐘 | 網路面板 | 通知中心（zh-TW） |
|---|---|---|
| ![](img/p4-x11-tray-progress.png) | ![](img/p4-x11-network.png) | ![](img/p4-x11-notifications-zh.png) |

**執行方式**：`scripts/linux/headless-session.sh x11 scripts/linux/smoke-status.sh <out>`。需要先跑 `scripts/linux/tools/build.sh`，建出新的 `sni-fixture`，它是用 zbus 寫的 SNI 測試項目，會把收到的點擊記錄到檔案。

本期只新增測試工具與情境，沒有修改產品程式。

## 共用程式的 bug（Windows 也會發生，未修改，請在 Windows 確認）

1. **英文語系的日曆面板顯示「Calendar unavailable」，通知清單也一併消失。**
   - 原因：`taskbar-ui/src/system_flyout.rs` 的 `calendar_month` 把 `status.date` 當成「年/月/日」解析，但英文的 `desktop-clock-date` 是「月/日/年」（`12/20/2026`）。解析失敗後，面板提早結束，通知清單沒有畫出來。
   - 日期是「日.月.年」的語系（de、it、pl……）也一樣。
   - 建議：改用 `TestClock` 的數值建立月曆，不要反解析顯示用的字串。
2. **通知時間以 UTC 顯示**（例如本地 21:05 顯示成 13:05）。
   - 原因：同一檔案的 `notification_time_label` 直接拿 unix 毫秒換算時分，沒有轉成本地時區。

## 已知限制

- 隔離會話沒有 PipeWire，也沒有 GTK 的 portal，所以音量面板與 GNOME 設定面板無法在 headless 環境截圖；音量改以本機唯讀讀取驗證。
- 本期沒有實際改動音量或 Wi-Fi，以免影響這台機器正在使用的網路與音訊。指令路徑：`wpctl set-volume`／`set-mute`、`nmcli connection up`／`device disconnect`，在 P0 已有輸出剖析的單元測試。

## 下一期（P5）

桌面與其他：

- 桌面圖示操作（開啟、重新命名、刪到垃圾桶）
- 系統效能與磁碟用量面板
- 主題
- SuperExplorer 交接，搭配本機已建好的 SuperExplorer Linux release
