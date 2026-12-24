# BaRenamer

一個用 Rust + Slint 寫的小巧批量重命名工具。

本來只是練手做的小玩具，功能參考了 Advanced Renamer，介面配色致敬了 Blue Archive 的風格。單一執行檔、不用安裝、開起來也算輕快，日常整理照片、影片或雜七雜八的檔案應該夠用。

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/D9521/BaRenamer)](https://github.com/D9521/BaRenamer/releases)

## 主要功能

- **13 種改名與整理規則 + 條件觸發**：
  - 新建名稱、替換、移除、移除模式、新增（前綴／後綴／指定位置）、大小寫轉換、修剪、重新編號、移動片段、批量對照、自訂清單（貼上每行新檔名）、**字元清理／正規化**（全形轉半形、拉丁去重音、清除控制／零寬字元、壓縮空白、移除空括號）、**修改時間戳**（修改／建立時間偏移、指定時間、讀取 EXIF 拍攝時間或檔名日期回寫，並支援撤銷還原）。
  - 每張規則卡皆可設定**獨立條件觸發**（檔名包含／不含、正則符合、副檔名、僅限檔案／僅限資料夾）。
  - 內建 6 種常用快速範本、可管理的「預設方案」，以及獨立的**復原規則／重做規則**編輯紀錄（與磁碟批次撤銷互不干擾）。
- **純文字 / 萬用字元 / 正則三模式**：替換、移除模式與批次條件勾選皆直接支援 Windows 習慣的萬用字元（`*`、`?`），並內建正則助手與即時捕獲測試（支援 `$1` / `\1` 反向引用與 `${1:upper}`、`${1:lower}`、`${1:title}` 大小寫轉換）。
- **5 分類標籤瀏覽器（點選即複製）**：依「檔名與序號／日期與時間／圖片 EXIF／音訊標籤／雜湊與 CSV」分類整理，支援原檔名、遞增／遞減序號、倒數單詞、上層資料夾名、檔案大小、當下時間、SHA-256 雜湊、隨機碼、EXIF、音訊標籤與 `<CSV:N>`；所有重型中繼資料皆採惰性計算。
- **三種執行模式、動態歸檔與安全撤銷**：
  - 支援重新命名、複製、移動；複製／移動的目標目錄支援**動態歸檔標籤**（例如 `D:\Photos\<Img Year>\<Img Month>`），自動防範路徑穿越並完整寫入撤銷紀錄。
  - 批處理過程支援**中途安全中止**，遇到檔案鎖定等失敗項目可一鍵**「僅保留失敗項重試」**；完成後可一鍵「立即撤銷本次」，或在「批次撤銷」視窗勾選部分檔案還原。
- **CSV 匯入／匯出與清單工具**：
  - 支援匯入 CSV（依列表順序或依第 1 欄檔名匹配），可透過 `<CSV:N>` 引用任意欄位或一鍵以第 2 欄覆寫新檔名；也可匯出帶 **UTF-8 BOM** 的預覽對照 CSV（Excel 開啟中文不亂碼）。
  - 支援**批次條件勾選**、清單反轉／隨機打亂，以及底部檢視器的新舊檔名**字元級紅綠 Diff 高亮**。
- **順手的小細節**：
  - 拖放檔案／資料夾，或 `Ctrl+V` 直接貼上檔案總管複製的檔案
  - 列表列支援雙擊單筆微調檔名、右鍵選單（複製檔名／僅保留或排除同副檔名）、副檔名快速篩選（輸入 `.jpg` 或點上方標籤）
  - 成對改名（例如同名 `.JPG` + `.RAW` / `.mp4` + `.srt` 共用同一個編號）
  - 內建自動更新：啟動時靜默檢查 GitHub 新版本（可在設定關閉或手動檢查），確認後自動下載、校驗 SHA-256 並替換重啟
  - 設定裡可一鍵加入 Windows 檔案總管右鍵選單（不需要管理員權限）

## 下載與便攜模式

前往 [GitHub Releases](https://github.com/D9521/BaRenamer/releases) 下載最新版本（支援 Windows 10 / 11，免安裝直接執行 `BaRenamer.exe`）。

### 便攜模式（Portable）

如果想把軟體和設定整個丟進隨身碟或雲端同步資料夾，可以用以下任一方式開啟便攜模式：

1. 直接下載 Release 裡的 `portable.zip` 解壓使用（裡面已附 `portable` 標記檔）。
2. 在軟體的 **設定 (`Ctrl + ,`) → 常規與介面** 裡點一下 **「啟用便攜模式」**（隨時也能一鍵切回本機模式，撤銷紀錄會自動一起搬過去）。
3. 手動在 `BaRenamer.exe` 旁邊建一個名為 `portable` 的空檔案，或用命令列加上 `--portable` 啟動。

**設定與紀錄存放位置：**
- **本機模式（預設）**：`%LOCALAPPDATA%\BaRenamer\`
- **便攜模式**：`BaRenamer.exe` 同層的 `data\` 資料夾

## 命令列模式（Headless CLI）

除了圖形介面，也支援在腳本或排程中以 `--cli` 無頭模式執行已存的預設方案或 `.json` 規則檔：

```powershell
# 查看完整命令列參數說明
.\BaRenamer.exe --cli --help

# 先預覽（--dry-run 不寫入磁碟），套用已存預設方案並遞迴處理 jpg
.\BaRenamer.exe --cli --preset "相機照片整理" -r --ext jpg --dry-run D:\Photos

# 實際執行：載入 JSON 規則檔並以動態資料夾歸檔
.\BaRenamer.exe --cli --preset .\rules.json --mode move --target-dir "D:\Archive\<Img Year>\<Img Month>" --conflict number D:\Inbox

# 搭配 CSV 對照檔依第 1 欄檔名匹配改名
.\BaRenamer.exe --cli --preset .\csv_rule.json --csv .\names.csv --csv-by-name D:\Docs
```

## 快捷鍵

| 快捷鍵 | 說明 |
|-------|------|
| `Ctrl + O` / `Ctrl + Shift + O` | 加入檔案／加入資料夾 |
| `Ctrl + V` | 貼上檔案總管複製的檔案或路徑 |
| `Ctrl + F` | 搜尋／篩選列表（輸入 `.jpg` 可精準篩副檔名） |
| `Ctrl + Shift + Z` / `Ctrl + Y` | 復原規則／重做規則（規則管線編輯紀錄） |
| `Ctrl + Enter` | 開始執行批處理 |
| `Ctrl + Z` | 開啟批次撤銷視窗（磁碟檔案還原紀錄） |
| `Ctrl + ,` | 開啟設定 |
| `F5` | 刷新磁碟狀態（移除已不存在的檔案） |
| `↑` / `↓` / `Space` / `Delete` | 上下選取列／勾選啟用／從列表移除 |

## 自己編譯

需要安裝支援 Rust Edition 2024 的工具鏈（Rust 1.85 以上）：

```powershell
# 開發執行
cargo run

# 編譯發行版（輸出在 target\release\BaRenamer.exe）
cargo build --release

# 執行靜態檢查與測試
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## 授權條款

本專案採用 [GNU GPLv3 (GPL-3.0-only)](LICENSE) 開源授權（配合 UI 框架 Slint 的開源條款）。

> 介面風格僅為個人興趣向 *Blue Archive* 致敬，與原作及官方無任何關聯。
