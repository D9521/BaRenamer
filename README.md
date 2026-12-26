<p align="center">
  <img src="assets/icon_256.png" alt="BaRenamer 圖示" width="84" />
</p>

<h1 align="center">BaRenamer</h1>

<p align="center">
  <strong>免安裝、超順手的 Windows 檔案批量重命名小工具</strong><br />
  不管是一次整理幾十張旅遊照片，還是上萬個雜亂檔案，都能邊看預覽邊改名，改錯隨時一鍵還原。
</p>

<p align="center">
  <a href="https://github.com/D9521/BaRenamer/releases/latest">
    <img src="https://img.shields.io/github/v/release/D9521/BaRenamer?label=最新版本&color=00B4F0" alt="最新版本" />
  </a>
  <img src="https://img.shields.io/badge/系統需求-Windows%2010%20%2F%2011-1B3A57" alt="Windows 10 / 11" />
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/開源授權-GPLv3-blue" alt="GPLv3" />
  </a>
</p>

<p align="center">
  <img src="docs/screenshots/main_preview.png" alt="BaRenamer 主畫面與即時預覽" width="100%" />
</p>

---

## 30 秒上手：只要三步

1. **把檔案放進來**：直接把檔案或資料夾**拖進視窗**，或在檔案總管複製檔案後按 `Ctrl + V` 貼上。
2. **選一個規則**：在左邊點現成的「常用範本」，或自由組合**加前綴、替換文字、補流水號、統一副檔名小寫**等規則，右邊清單會**立刻顯示改完的樣子**。
3. **按下開始**：確認新檔名都沒問題後，點右上角黃色的 **「開始批處理」** 就完成！

---

## 日常最實用的幾個亮點

### 1. 改之前先看清楚，重名會自動提醒
- 每調整一個字，右邊清單都會即時更新；點選任一檔案，下方會用**紅綠底色**標出刪掉和新增的字，一眼就看懂改了哪裡。
- 如果改名後出現撞名或 Windows 不允許的符號，軟體會先擋下來提醒，也可以切換成「自動補編號」（像 `_1`、`_2`）幫你排開。
- 偶爾有某一兩個檔案想單獨微調，**雙擊那一列**就能直接改，不用動到整組規則。

### 2. 不用背語法，點一下就能插入日期、序號與拍照時間

<p align="center">
  <img src="docs/screenshots/tag_browser.png" alt="標籤瀏覽器" width="92%" />
</p>

- 打開上方 **「標籤」**，直接點選想要的項目就能複製貼上，像是：
  - **流水號**：`001`、`002`、`003`（也可以每個資料夾各自重頭編號）
  - **上層資料夾名**：例如把資料夾裡的照片直接命名成 `東京自由行_001.jpg`
  - **照片拍攝日期與相機型號**：自動抓相片原本的拍攝時間來命名，甚至能一鍵依「年份／月份」自動移動歸檔到對應資料夾
  - **音樂資訊**：自動讀取歌手、歌名、專輯、音軌編號
  - **Excel / CSV 對照表**：手上有檔名清單時，直接匯入就能批次套用，也能把預覽結果匯出成表格存底
- **成對檔案一起改**：開啟後，同名照片與原檔（例如 `.JPG` + `.RAW`）或影片加字幕（`.mp4` + `.srt`）會自動共用同一個編號，不怕配對錯亂。

### 3. 改錯也不怕，隨時可以一鍵反悔

<p align="center">
  <img src="docs/screenshots/undo_batch.png" alt="批次撤銷視窗" width="92%" />
</p>

- 每次執行改名、移動或修改檔案時間，軟體都會自動記下一筆還原紀錄。
- 就算不小心改錯，點上方 **「批次撤銷」**（或按 `Ctrl + Z`）就能把整批檔案安全還原回原本的名字，也可以只勾選其中幾個檔案單獨還原。
- 左邊調整規則的過程也有獨立的 **「復原規則／重做規則」**，試規則怎麼亂調都能輕鬆退回上一步。

### 4. 免安裝、可裝進隨身碟，還能加到滑鼠右鍵

<p align="center">
  <img src="docs/screenshots/settings.png" alt="系統設定視窗" width="92%" />
</p>

- **免安裝、零廣告**：只有單一執行檔，開起來輕快不卡頓，沒在用時會自動省電並釋放記憶體。
- **右鍵選單一鍵加入**：在「設定」點一下即可加入 Windows 檔案總管右鍵選單（不需要系統管理員權限），以後選好檔案按右鍵就能直接送進 BaRenamer。
- **一鍵切換隨身版（便攜模式）**：想放進隨身碟或雲端硬碟帶著走，在設定裡切換即可，設定與還原紀錄會全部跟著軟體走。
- **內建更新檢查**：有新版本時會在上方提醒，經你確認後自動下載並完成更新。

---

## 要下載哪一個？

請前往 [**GitHub Releases 下載最新正式版**](https://github.com/D9521/BaRenamer/releases/latest)（支援 Windows 10 / 11 64 位元）：

| 下載檔案 | 適合誰 | 使用方式 |
|---|---|---|
| **`BaRenamer-v1.0.0-windows-x86_64.exe`** | **大多數一般用戶** | 下載後點兩下直接用，不用安裝（設定自動存在系統使用者資料夾） |
| **`BaRenamer-v1.0.0-windows-x86_64-portable.zip`** | **想放隨身碟／雲端同步帶著走** | 解壓縮後直接點裡面的 `BaRenamer.exe`，所有設定與撤銷紀錄都留在同資料夾的 `data\` 裡 |

> **小提示**：如果不小心抓了 `.exe` 但之後想改用隨身版，隨時到軟體內的 **「設定 → 常規與介面 → 啟用便攜模式」** 一鍵切換即可，不需要重新設定。

---

## 常用快捷鍵

| 快捷鍵 | 用途 |
|---|---|
| `Ctrl + O` / `Ctrl + Shift + O` | 加入檔案／加入資料夾 |
| `Ctrl + V` | 直接貼上從檔案總管複製的檔案 |
| `Ctrl + F` | 快速篩選清單（輸入 `.jpg` 可只看該副檔名） |
| `Ctrl + Enter` | 開始執行批處理 |
| `Ctrl + Z` | 開啟「批次撤銷」還原改名紀錄 |
| `Ctrl + ,` | 開啟設定 |
| `F5` | 重新整理檔案狀態 |

---

<details>
<summary><strong>進階用法：命令列自動化 &amp; 開發者自行編譯</strong></summary>

### 命令列模式（適合排程或自動化腳本）

```powershell
# 查看所有命令列參數
.\BaRenamer.exe --cli --help

# 先試跑預覽（--dry-run 不會真的改動檔案）
.\BaRenamer.exe --cli --preset "照片整理" -r --ext jpg --dry-run D:\Photos

# 套用 JSON 規則並依拍攝年份／月份自動移動歸檔
.\BaRenamer.exe --cli --preset .\rules.json --mode move --target-dir "D:\Archive\<Img Year>\<Img Month>" --conflict number D:\Inbox
```

### 自行編譯（需 Rust 1.85+ / Edition 2024）

```powershell
# 編譯發行版（輸出位於 target\release\BaRenamer.exe）
cargo build --release

# 執行格式、靜態檢查與完整測試
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

</details>

---

## 授權與致謝

本專案採用 [GNU GPLv3](LICENSE) 開源授權，歡迎自由使用與回饋建議。  
介面風格僅為個人興趣致敬 *Blue Archive*，與原作及官方無任何關聯。
