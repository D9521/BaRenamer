# BaRenamer

一個用 Rust + Slint 寫的小巧批量重命名工具。

本來只是練手做的小玩具，功能參考了 Advanced Renamer，介面配色致敬了 Blue Archive 的風格。單一執行檔、不用安裝、開起來也算輕快，日常整理照片、影片或雜七雜八的檔案應該夠用。

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/D9521/BaRenamer)](https://github.com/D9521/BaRenamer/releases)

## 主要功能

- **10 種常用改名規則**：新建名稱、替換（支援正則）、移除、移除模式、新增、大小寫轉換、修剪、重新編號、移動片段、批量對照，可以多條疊加並即時預覽結果。
- **常用標籤插入**：內建標籤選擇器，可直接插入原檔名、遞增序號、上層資料夾名、檔案日期、相片拍攝資訊（EXIF）與音樂標籤（演出者／標題／專輯／音軌）。
- **三種執行模式與防呆**：支援重新命名、複製、移動；檔名衝突時可選擇報錯、自動補編號或跳過；支援 `a ↔ b` 互換與純大小寫修改。
- **撤銷紀錄**：每次批量改名都會留紀錄，改錯了可以整批或勾選部分檔案還原。
- **順手的小細節**：
  - 拖放檔案或資料夾直接匯入
  - 成對改名（例如同名 `.JPG` + `.RAW` / `.mp4` + `.srt` 共用同一個編號）
  - 預設規則可存成 JSON 下次載入
  - 設定裡可一鍵加入 Windows 檔案總管右鍵選單（不需要管理員權限）

## 下載與便攜模式

前往 [GitHub Releases](https://github.com/D9521/BaRenamer/releases) 下載最新版本（支援 Windows 10 / 11，免安裝直接執行 `BaRenamer.exe`）。

### 便攜模式（Portable）

如果想把軟體和設定整個丟進隨身碟或雲端同步資料夾，可以用以下任一方式開啟便攜模式：

1. 直接下載 Release 裡的 `portable.zip` 解壓使用（裡面已附 `portable` 標記檔）。
2. 在軟體的 **設定 (`Ctrl + ,`) → 一般設定** 裡點一下 **「啟用便攜模式」**（隨時也能一鍵切回本機模式，撤銷紀錄會自動一起搬過去）。
3. 手動在 `BaRenamer.exe` 旁邊建一個名為 `portable` 的空檔案，或用命令列加上 `--portable` 啟動。

**設定與紀錄存放位置：**
- **本機模式（預設）**：`%LOCALAPPDATA%\BaRenamer\`
- **便攜模式**：`BaRenamer.exe` 同層的 `data\` 資料夾

## 快捷鍵

| 快捷鍵 | 說明 |
|-------|------|
| `Ctrl + O` | 加入檔案 |
| `Ctrl + Shift + O` | 加入資料夾 |
| `Ctrl + F` | 搜尋／篩選列表 |
| `Ctrl + Z` | 開啟撤銷紀錄 |
| `Ctrl + ,` | 開啟設定 |
| `Delete` | 從列表移除選取列（不會刪除本機檔案） |

## 自己編譯

需要安裝支援 Rust Edition 2024 的工具鏈（Rust 1.85 以上）：

```powershell
# 開發執行
cargo run

# 編譯發行版（輸出在 target\release\BaRenamer.exe）
cargo build --release

# 執行測試
cargo test
```

## 授權條款

本專案採用 [GNU GPLv3 (GPL-3.0-only)](LICENSE) 開源授權（配合 UI 框架 Slint 的開源條款）。

> 介面風格僅為個人興趣向 *Blue Archive* 致敬，與原作及官方無任何關聯。
