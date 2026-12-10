# 桌面端 USB 手把支援設計

> 層次定位：第 1 層（Codebase 設計）與第 4 層（行為驗證）擴充設計。
> 目前狀態：✅ **Phase 1–3 已實作**（支援桌面端「USB 手把 ↔ 鍵盤」自動切換、手把即時狀態列、`gilrs`／Switch Pro HID 輪詢、互動按鍵重新綁定與 JSON 設定持久化）。
> 相關文件：[文件索引](README.md) ｜ [系統架構](架構.md) ｜ [系統與協作分工](分工.md) ｜ [建置與開發指南](建置與開發.md) ｜ [五層品質防線](quality-model.md)

這份文件規劃如何在 **僅限電腦版（Windows / macOS / Linux）** 的範圍內支援任意 USB 手把（含各類第三方／非標準 HID 控制器），同時維持現有按鍵同步契約與行動端／Web 建置潔淨。

---

## 一、設計原則與架構選型

1. **收集層放在 Rust FFI 邊界層（`gilrs`），不放進模擬核心**
   - 依 [`分工.md`](分工.md#L26-L31)，[`rust/src/joypad.rs`](../rust/src/joypad.rs) 必須保持無頭純淨、不依賴平台周邊裝置。
   - 建議於邊界層新增桌面專用模組（例如 `rust/src/gamepad.rs`），透過 [`gilrs`](https://crates.io/crates/gilrs)（內建 SDL GameControllerDB 與原始 HID/DirectInput/XInput 事件）統一處理各廠牌與雜牌 USB 手把。
2. **嚴格平台隔離（只支援電腦版）**
   - 在 [`rust/Cargo.toml`](../rust/Cargo.toml) 使用條件依賴，確保 Android / iOS / Web 完全不編譯也不連結手把程式庫：
     ```toml
     [target.'cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))'.dependencies]
     gilrs = "0.11" # 實際版本依實作時選擇
     ```
   - Rust 端以 `#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]` 隔離實作，非桌面目標提供空實作（no-op）或僅保留原介面。
   - Flutter 端以現有桌面平台判斷邏輯（對應 [`lib/main.dart#L87-L98`](../lib/main.dart#L87-L98) 的 `Windows / Linux / macOS` 分支，且 `!kIsWeb`）決定是否顯示手把狀態與映射設定 UI。
3. **雙來源按鍵合併，絕不互相覆蓋**
   - 目前 [`GameBoyEmulator::sync_buttons`](../rust/src/api.rs#L324-L342) 直接接收 Flutter 端傳來的 8-bit `pressed_mask` 並覆寫 `Joypad`。
   - 若直接由手把輪詢去改 `Joypad`，下一次鍵盤或觸控的 `sync_buttons` 就會把實體手把按鍵洗掉。因此必須拆成兩個來源做 OR 合併：

```mermaid
flowchart LR
    UI["Flutter 輸入<br/>(鍵盤 / 觸控 / D-Pad)"] -- "syncButtons(ui_mask, revision)" --> Merge["GameBoyEmulator<br/>ui_mask | gamepad_mask"]
    USB["桌面 USB 手把<br/>(gilrs 輪詢 + 映射表)"] -- "gamepad_mask" --> Merge
    Merge -- "合併後 8-bit mask" --> Joypad["Joypad::set_key()<br/>(0xFF00 + 邊緣中斷)"]
```

---

## 二、「任何 USB 手把」的關鍵相容性設計

市面上的平價或第三方 USB 手把（非標準 XInput）常出現按鈕編號不固定、十字鍵回報為 HAT/POV 軸、或 A/B/Start 錯位問題，必須在規格內納入以下三項處理：

### 1. 多形態輸入正規化
將三種常見實體訊號統一正規化為 `ButtonType`（`A / B / Start / Select / Up / Down / Left / Right`）：
- **標準數位按鈕**：直接對應 Game Boy 8 個按鍵。
- **D-Pad / HAT（POV Switch）**：部分 USB 手把的十字鍵屬於軸向或 HAT 事件而非按鈕，需獨立解碼為方向鍵集合。
- **左類比搖桿（Analog Stick）**：套用明確 **Dead Zone**（建議預設閾值 `±0.35`，可比照 [`_DPadControl`](../lib/main.dart#L630-L685) 概念避免飄移誤觸），超過閾值才觸發對應方向 bit。

### 2. 可自訂按鍵映射（Mapping Profile）與持久化
- **預設映射**：優先套用標準 Gamepad 對應（如 South/East → `B/A` 或依使用者習慣切換）。
- **互動式重新綁定（Learn / Calibration Mode）**：
  - 透過 FFI 監聽下一筆原始實體按鈕或軸向事件，讓使用者依序按下目標 USB 手把上的按鍵來綁定 `A / B / Start / Select / Up / Down / Left / Right`。
- **設定檔持久化**：依裝置識別（如裝置名稱 / Vendor ID / Product ID / UUID）存成設定檔（JSON），重新插拔同一支手把自動套用。

### 3. 熱插拔與卡鍵防護
- **斷線自動清零**：當 `gilrs` 收到手把 `Disconnected` 事件或設備異常消失時，立即把該裝置貢獻的 `gamepad_pressed_mask` 歸零並同步至 `Joypad`，避免遊戲角色持續朝同一方向移動。
- **ROM 切換隔離**：切換 ROM 建立新 `GameBoyEmulator` Session 時重置手把當前按壓緩衝，只保留映射設定檔。
- **失焦保護（可選設定）**：提供「視窗未聚焦時忽略手把輸入」開關，避免使用者切去別的視窗打字時同時操控遊戲。

---

## 三、型別邊界與 FFI 介面規劃（第 1、2 層）

依 [`quality-model.md`](quality-model.md) 原則，禁止使用多個 `bool` 拼湊手把狀態：

- **Rust 端邊界狀態**：
  - 內部領域列舉 `GamepadState`（[`rust/src/gamepad.rs`](../rust/src/gamepad.rs)）：`UnsupportedPlatform`（非桌面）／`Disconnected`／`Connected { device_name, mask }`。
  - FFI 邊界型別（[`rust/src/api.rs`](../rust/src/api.rs)）：`GamepadStatus`（`GamepadStatusKind` + `device_name` + `pressed_mask`）、`GamepadDeviceInfo`、`GamepadProfileInfo`、`GamepadButtonBindingInfo`、`GamepadCapturedInput`。
  - `InputMerger` + 桌面 `DesktopInputPreference`（[`lib/src/desktop_input.dart`](../lib/src/desktop_input.dart)）：無 USB 手把時自動切回鍵盤；偵測到 USB 手把時自動切為手把優先並暫停鍵盤遊戲按鍵（保留手動「改用鍵盤」切換與螢幕虛擬按鍵）。
- **FFI 介面（[`rust/src/api.rs`](../rust/src/api.rs)）**：
  - `poll_gamepad()`（於 `step_frame()` 前自動呼叫）、`set_gamepad_enabled(enabled)`、`gamepad_state()`、`list_connected_gamepads()`、`detect_connected_gamepads()`、`poll_desktop_gamepad_status()`。
  - 按鍵設定與擷取：`get_gamepad_profile(...)`、`set_gamepad_button_binding(...)`、`reset_gamepad_profile(...)`、`begin_gamepad_capture()`、`poll_gamepad_capture()`（設定檔自動儲存為 `gamepad_mappings.json`）。
  - 變更 [`rust/src/api.rs`](../rust/src/api.rs) 後須依 [`建置與開發.md`](建置與開發.md#三修改-ffi-介面與重新產生綁定) 重產 FRB 綁定。

---

## 四、對建置與品質防線的影響

| 項目 | 說明與注意事項 |
| --- | --- |
| **Linux 建置依賴** | `gilrs` 在 Linux 依賴 `udev`（例如 Debian/Ubuntu 需安裝 `libudev-dev`）；實作時須同步更新 [`建置與開發.md`](建置與開發.md#各平台額外需求) |
| **Rust 單元測試（第 4 層）** | 即使無實體手把連接，仍須針對「雙來源 mask OR 合併」、「類比軸 dead zone 邊界」、「HAT 方向轉換」與「斷線自動歸零」撰寫純函式單元測試 |
| **無安全退化** | 維持 `cargo clippy --manifest-path rust/Cargo.toml --all-targets -- -D warnings` 0 warning，不新增非必要 `unsafe` 與 `unwrap()` |

---

## 五、分階段實作路線

| 階段 | 目標 | 主要範圍 | 驗收基準 | 狀態 |
| --- | --- | --- | --- | --- |
| **Phase 1：雙來源輸入合併** | 拆出 `ui_mask` 與 `gamepad_mask` 合併邏輯 | [`rust/src/api.rs`](../rust/src/api.rs)（`InputMerger`） | 既有按鍵單元測試與鍵盤／觸控行為 0 回歸 | ✅ 已完成 |
| **Phase 2：桌面 `gilrs` 輪詢與正規化** | 實作 `gamepad.rs`（桌面 `cfg`）、數位鍵／HAT／類比軸轉換與斷線清零，並於 Windows 補齊 Switch Pro USB（`0x057E:0x2009`）HID 握手與 `0x30` 解碼 | [`rust/Cargo.toml`](../rust/Cargo.toml)、[`rust/src/gamepad.rs`](../rust/src/gamepad.rs)、[`rust/src/switch_pro_hid.rs`](../rust/src/switch_pro_hid.rs)、[`rust/src/api.rs`](../rust/src/api.rs) | 電腦版接上標準與第三方 USB 手把（含 8BitDo Switch / X-Input 模式）可正常偵測與遊玩；非桌面以空實作隔離 | ✅ 已完成 |
| **Phase 3：自訂映射 UI 與持久化** | 桌面端加入手把狀態列、「USB 手把 ↔ 鍵盤」自動切換、互動按鍵綁定對話框與 JSON 設定儲存 | [`lib/main.dart`](../lib/main.dart)、[`lib/src/desktop_input.dart`](../lib/src/desktop_input.dart)、[`rust/src/gamepad.rs`](../rust/src/gamepad.rs)、[`rust/src/api.rs`](../rust/src/api.rs) | `dart format` 0 diff、`flutter test` 5 passed、`cargo test` 49 passed；重開 App 後自訂按鍵保留 | ✅ 已完成 |

---

## 相關文件

- 回到 [`README.md`](README.md)（文件索引）
- 前往 [`架構.md`](架構.md)（系統整體資料流與演進總表）
- 前往 [`分工.md`](分工.md)（Flutter 與 Rust 邊界職責）
- 前往 [`建置與開發.md`](建置與開發.md)（各平台工具鏈與 FRB 重新產生流程）
