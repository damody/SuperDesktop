# P6 報告：封裝、安裝與最終冒煙（2026-12-20）

## 結論

| 項目 | 結果 |
|---|---|
| release 建置 | ✅ `superdesktop-app` 加上 4 個 host |
| tarball | ✅ `scripts/linux/package.sh` 產出 `superdesktop-0.1.0-linux-x86_64.tar.gz`，可選擇一起打包 SuperExplorer |
| 安裝 | ✅ `install.sh --autostart`：binaries 裝到 `~/.local/lib/superdesktop`；另建 `~/.local/bin/superdesktop`、選單項目、autostart，並安裝及啟用 GNOME 擴充 |
| GNOME 擴充安裝 | ✅ `install-gnome-extension.sh`：可執行 `gnome-extensions enable` 時直接啟用，否則寫入 `enabled-extensions`，下次登入生效 |
| 最終冒煙：GNOME Wayland（XWayland） | ✅ 安裝 → 用 autostart 的 Exec 啟動 → 開始搜尋並啟動 → 工作列點擊切換 → Alt+Tab 切換 |
| 最終冒煙：X11 | ✅ 同上 |
| 交接文件 | ✅ `docs/linux/LINUX_HANDOFF.md` |

兩種模式的 `steps.txt` 都顯示：

- 點工作列後，作用中視窗是 xclock。
- Alt+Tab 確認後，作用中視窗是 xeyes。
- 4 個 host 都由主程式帶起。

安裝都在隔離的 HOME 與 session bus 中進行。使用者真實的 `org.gnome.shell enabled-extensions` 沒有變動。

執行方式：

```bash
scripts/linux/headless-session.sh x11 scripts/linux/smoke-release.sh <out> <tarball>
```

Wayland 模式另外要設 `SD_FAKE_SYSTEMD`。

截圖見 `LINUX_HANDOFF.md` 的「功能狀態」一節。

## 本期修改

只新增腳本與文件，沒有修改產品程式：

- `scripts/linux/package.sh`
- `scripts/linux/install.sh`
- `scripts/linux/install-gnome-extension.sh`
- `scripts/linux/smoke-release.sh`
