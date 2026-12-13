# BaRenamer

> 高效能、輕量級的桌面批量檔案重命名工具 —— 以 Rust 與 Slint 打造，靈感源自 Advanced Renamer，結合清爽的 Blue Archive 風格介面。

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](https://www.rust-lang.org/)
[![UI](https://img.shields.io/badge/UI-Slint%201.19-blue.svg)](https://slint.dev/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6.svg)](#系統需求與建置)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

## 專案特色

- **極致效能與低記憶體佔用**：純 Rust 核心引擎搭配 Slint 軟體渲染器（預設無須 GPU 加速，極低記憶體佔用），透過預編譯規則管線與背景執行緒即時預覽數萬個檔案。
- **10 種可組合的重命名方法管線**：支援自由排序、啟用／停用、摺疊與複製規則卡片，並可個別指定套用範圍（主檔名、副檔名或完整檔名）。
- **豐富的標籤語法（Tag Engine）**：內建分類標籤瀏覽器，支援序號遞增、目錄層級、檔案時間、相片 EXIF 與音訊中繼資料（惰性讀取，僅在使用對應標籤時才解析檔案）。
- **安全可靠的兩階段批處理執行器**：
  - 自動偵測並無損處理互換循環（如 `a.txt ↔ b.txt`）、平移鏈（`1.txt → 2.txt → 3.txt`）與大小寫不敏感檔案系統上的純大小寫重命名（`photo.jpg → PHOTO.jpg`）。
  - 支援 **重新命名 / 複製 / 移動** 三種模式，跨磁碟區移動自動降級為「複製 + 驗證 + 刪除」。
  - 內建衝突處理策略（阻止報錯、自動補編號、跳過忽略）與非法字元處理策略（報錯、移除、替換）。
- **持久化撤銷日誌（Undo Journal）**：每次批處理皆以 JSONL 記錄，支援預檢檔案狀態、完整或局部勾選還原，並自動維護保留批次與天數上限。
- **可便攜式（Portable Mode）綠色免安裝**：單一執行檔即開即用，支援一鍵切換為便攜模式，將設定檔與撤銷日誌集中存放在程式旁的 `data/` 資料夾，完全不寫入系統 `%LOCALAPPDATA%`，方便放入隨身碟或雲端同步目錄。
- **Windows 深度整合**：
  - 免系統管理員權限（寫入 `HKCU\Software\Classes`）一鍵註冊／移除檔案總管右鍵選單。
  - 內建單一實例（Single-Instance Loopback IPC），在檔案總管中多選檔案右鍵啟動時自動合併匯入同一個視窗。
  - 支援檔案／資料夾拖放匯入、自然排序、成對重命名（Pair Renaming，如 RAW + JPG 同步改名）以及 JSON 預設方案匯入／匯出。

---

## 支援的重命名方法（10 種）

| # | 方法名稱 | 說明 |
|---|---------|------|
| 1 | **新建名稱（NewName）** | 使用標籤範本重新生成檔名（例如 `<Name>_<Inc Nr:1:1:3>`） |
| 2 | **替換（Replace）** | 搜尋並替換指定字串或正規表達式，支援全部／首次／末次與區分大小寫 |
| 3 | **移除（Remove）** | 依起始字元位置與長度移除片段，支援自末尾反向計算 |
| 4 | **移除模式（RemovePattern）** | 移除符合指定文字或正規表達式的內容 |
| 5 | **新增（Add）** | 在指定位置插入文字或標籤，支援從開頭或末尾定位 |
| 6 | **大小寫轉換（NewCase）** | 支援全小寫、全大寫、單詞首字母大寫、句首大寫與反轉大小寫 |
| 7 | **修剪（Trim）** | 清除開頭、結尾或兩側的空白字元或自訂字元集 |
| 8 | **重新編號（Renumber）** | 重新編排檔名中的既有數字，支援順序遞增、目錄重置、相對偏移與補零 |
| 9 | **移動片段（Move）** | 擷取檔名中的特定字元區段並移動至新位置 |
| 10 | **批量對照（ListReplace）** | 依多組替換對照表批次替換，支援正規表達式與大小寫設定 |

---

## 標籤語法一覽

在支援範本的欄位中可直接輸入或透過「標籤瀏覽器」點選插入：

| 分類 | 標籤語法 | 說明 | 範例輸出 |
|------|---------|------|---------|
| **名稱與序號** | `<Name>` / `<Ext>` | 原主檔名（不含副檔名）／原副檔名 | `DSC_0001` / `jpg` |
| | `<Inc Nr:1:1:3>` | 遞增序號（`起始:步進:補零`） | `001, 002, 003` |
| | `<Inc Nr:1:1:3:dir>` | 遞增序號（依資料夾重置） | 每目錄從 `001` 起 |
| | `<Inc Alpha:A>` | 遞增英文字母（小寫用 `a`） | `A, B, ..., Z, AA` |
| | `<DirName:1>` | 上一層資料夾名稱（`2` 為上兩層） | `Trip2025` |
| | `<Word:1>` / `<Substr:1:4>` | 第 N 個單詞／擷取子字串（支援負數倒數） | `hello` / `abcd` |
| **日期與時間** | `<Year>` `<Month>` `<Day>` `<Hour>` `<Min>` `<Sec>` | 檔案修改時間（加上 `:created` 可取建立時間，如 `<Year:created>`） | `2025`, `08`, `14` |
| **相片 EXIF** | `<Img Year>` `<Img Month>` `<Img Day>` | 拍攝日期（惰性讀取） | `2025`, `08`, `14` |
| | `<Img CameraMake>` `<Img CameraModel>` | 相機廠牌與機型（惰性讀取） | `Sony`, `ILCE-7M4` |
| **音訊中繼資料** | `<Audio Artist>` `<Audio Title>` `<Audio Album>` `<Audio Track>` | ID3 / FLAC / MP4 音訊標籤（惰性讀取） | `Artist`, `01` |

---

## 快捷鍵

| 快捷鍵 | 功能 |
|-------|------|
| `Ctrl + O` | 加入檔案 |
| `Ctrl + Shift + O` | 加入資料夾 |
| `Ctrl + F` | 聚焦預覽清單篩選欄 |
| `Ctrl + Z` | 開啟撤銷紀錄視窗 |
| `Ctrl + ,` | 開啟設定視窗 |
| `Delete` | 從清單移除目前選取的列（不會刪除磁碟檔案） |
| `Esc` | 關閉目前開啟的對話視窗 |

---

## 專案架構

```text
BaRenamer/
├── assets/                     # 應用程式圖示與 Windows 資源檔 (app.rc, icon.ico, icon_*.png)
├── src/
│   ├── lib.rs                  # 純 Rust 核心函式庫入口（零 UI 依賴）
│   ├── main.rs                 # 桌面應用主程式與 UI 狀態協調器
│   ├── core/
│   │   ├── model.rs            # 資料模型、目錄池 (DirPool) 與狀態列舉
│   │   ├── pipeline.rs         # 10 種重命名方法與預編譯管線引擎
│   │   ├── tags.rs             # 預編譯標籤 AST 與格式化引擎
│   │   ├── metadata.rs         # EXIF / 音訊中繼資料惰性快取
│   │   ├── collision.rs        # 檔名驗證、非法字元處理與衝突解決
│   │   ├── executor.rs         # 兩階段循環安全執行規劃與磁碟操作
│   │   ├── undo.rs             # JSONL 持久化撤銷日誌與局部還原
│   │   ├── scanner.rs          # 增量目錄掃描與篩選
│   │   ├── preset.rs           # 規則管線 JSON 預設方案讀寫
│   │   ├── config.rs           # 應用程式設定、視窗幾何記憶與本機／便攜儲存模式管理
│   │   └── shell_ext.rs        # Windows 檔案總管右鍵選單註冊 (HKCU)
│   └── ui_bridge/
│       ├── worker.rs           # 背景工作執行緒（防抖預覽、掃描與執行）
│       ├── table_model.rs      # 虛擬化預覽表格模型、排序與篩選
│       ├── method_mapper.rs    # 核心規則節點與 Slint UI 資料雙向映射
│       ├── file_dialog.rs      # 原生 Windows COM 檔案／資料夾選擇視窗
│       ├── drag_drop.rs        # 視窗拖放事件與幾何還原掛鉤
│       └── single_instance.rs  # 單實例本機 IPC 路徑合併轉發
├── ui/                         # Slint 介面宣告檔（主視窗、工具列、規則面板、預覽表與對話框）
├── tests/                      # 整合測試與效能基準測試
├── build.rs                    # Slint UI 編譯與 Windows EXE 圖示嵌入腳本
└── Cargo.toml
```

---

## 系統需求與建置

### 環境需求

- **Rust 工具鏈**：支援 Rust Edition 2024（建議 Rust 1.85 或更新版本）
- **作業系統**：主要針對 Windows 10 / 11 設計與測試（建置時若已安裝 Windows SDK 的 `rc.exe`，將自動嵌入 `BaRenamer.exe` 應用程式圖示）

### 常用指令

```powershell
# 開發模式執行（加入 --portable 可強制以便攜模式啟動）
cargo run
cargo run -- --portable

# 建置最佳化發行版（輸出位於 target\release\BaRenamer.exe）
cargo build --release

# 選用 FemtoVG OpenGL 渲染器建置（預設為純軟體渲染以維持極低記憶體佔用）
cargo build --release --features femtovg

# 執行完整單元與整合測試
cargo test
```

---

## 便攜模式（Portable Mode）

BaRenamer 原生支援**綠色便攜運行**，不需安裝且可將所有設定與撤銷歷史完整隨身攜帶。啟用後視窗標題會顯示 `BaRenamer [Portable]`，所有資料均集中於執行檔同層的 `data/` 目錄：

```text
BaRenamer/
├── BaRenamer.exe
├── portable                    # 便攜模式標記檔（由設定畫面自動建立或手動放置）
└── data/
    ├── config.json             # 應用程式設定、視窗位置與上次規則管線
    └── undo/
        └── *.jsonl             # 歷史撤銷日誌
```

### 啟用便攜模式的 3 種方式

1. **介面一鍵切換（推薦）**：開啟「設定 (`Ctrl + ,`) → 一般設定 → 便攜模式」，點擊 **「啟用便攜模式」**。系統會自動建立 `portable` 標記檔與 `data/` 目錄，並將現有設定與歷史撤銷日誌無損遷移過去；日後亦可隨時點擊 **「切回本機模式」** 並自動遷回。
2. **手動標記檔**：在 `BaRenamer.exe` 同層目錄建立空白檔案 `portable`（或 `portable.flag`），或直接放置既有 `data/config.json`，下次啟動即自動進入便攜模式。
3. **命令列參數**：以 `BaRenamer.exe --portable` 啟動，本次執行將強制使用程式旁的 `data/` 目錄（不修改本機設定）。

---

## 設定與資料儲存位置

BaRenamer 依運行模式自動選擇資料目錄（皆無須系統管理員權限）：

| 模式 | 設定檔 (`config.json`) | 撤銷日誌 (`*.jsonl`) |
|------|----------------------|---------------------|
| **本機模式（預設）** | `%LOCALAPPDATA%\BaRenamer\config.json` | `%LOCALAPPDATA%\BaRenamer\undo\` |
| **便攜模式（Portable）** | `<程式目錄>\data\config.json` | `<程式目錄>\data\undo\` |

- **右鍵選單登錄機碼**（僅於使用者主動註冊時寫入）：`HKCU\Software\Classes\{*,Directory,Directory\Background}\shell\BaRenamer`

---

## 授權條款（License）

本專案採用 **[GNU General Public License v3.0 (GPL-3.0-only)](LICENSE)** 開源授權條款，與專案所使用之 Slint UI 框架的 GPLv3 授權條款相容。

> 註：本專案介面配色與視覺風格係受 *Blue Archive* 啟發之非官方致敬設計，與原作版權方無任何官方關聯。
