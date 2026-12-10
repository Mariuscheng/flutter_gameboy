# 五層品質防線

> 目的：讓「能跑，但其實是 slop」的程式碼在 merge 前就被擋下。
> 原則：越早的層次越便宜；越晚的層次越貴，而且不能取代前面的層次。

## 為什麼要分層

AI 協作產生的程式碼，問題通常不是「編譯不過」，而是：

- 用 `dynamic`、`!`、`catch (e)` 繞過型別與錯誤處理。
- 用幾個 bool 加 nullable 拼出「大部分時候正確」的狀態機。
- 留下沒人用的程式碼、沒人跑的測試、沒人看的 warning。
- PR 看起來很綠，但其實沒有 required check，照樣可以 merge。

這些問題的攔截點不同：狀態設計要靠人與 review，空值靠編譯器，壞 pattern 靠 lint，邏輯錯靠測試，最後由 CI 把它們變成 merge 的必要條件。任何一層缺席，其他層就會被迫做它不擅長的事。

## 總覽

| 層次 | 防線 | 目的 | 主要落地 | 狀態 |
| --- | --- | --- | --- | --- |
| 1 | Codebase 設計 | 令錯誤狀態根本無法表達 | sealed class、enum、parse don't validate | 🟡 部分 |
| 2 | Compiler / type | 防止空值、未處理錯誤、借用錯誤 | Dart sound null safety、Rust ownership / `Result` | 🟡 部分 |
| 3 | 靜態檢查 | 防止壞 pattern、unsafe、依賴問題 | `analysis_options.yaml`、clippy、format | ✅ 已落地 |
| 4 | 行為驗證 | 防止邏輯錯、回歸、效能退化 | `flutter test`、`cargo test`、integration test | 🟡 部分（本機） |
| 5 | CI 硬閘 | Agent 交到爛 PR 都 merge 不到 | GitHub Actions + branch protection | 🟡 部分 |

狀態定義：✅ 已落地並會阻擋；🟡 部分落地或有缺口；⬜ 尚未開始。

---

## 第 1 層：Codebase 設計

**目的：令錯誤狀態根本無法表達（make illegal states unrepresentable）。**

這一層不靠工具，靠型別與邊界設計。原則是：與其寫檢查去擋錯誤狀態，不如讓那個狀態在建構時就無法產生。

### 手法

1. **用型別表達狀態，不要用 bool 組合。**
   一個 `bool isLoading` 加上一個 `String? error`，可以表達「loading 且有 error」這種不該存在的狀態。改用 `sealed class` 或 `enum`，每個狀態只帶它需要的資料。
2. **Parse, don't validate。**
   在邊界（檔案選擇器、FFI、網路）把原始輸入解析成 domain type；之後的程式碼只接受合法型別，不再重複檢查。
3. **把 invariant 收進建構子。**
   建構子負責檢查或轉換，物件一旦存在就保證合法；不要讓每個使用端各自補 `assert`。
4. **邊界與核心分離。**
   產生的 FFI 型別、平台型別留在邊界層；UI 與模擬核心使用自己的 domain type。

### 本 repo 現況

- ✅ `ButtonType` 是 enum，`pressedMaskForButtons()` 用 exhaustive `switch` 轉成 bitmask，不可能漏掉按鍵。（[`lib/src/input_mask.dart`](../lib/src/input_mask.dart)）
- ✅ Rust 端已用 enum 表達狀態：PPU 的 `LcdMode`、`SpriteSize`（[`rust/src/ppu.rs`](../rust/src/ppu.rs)），以及 MMU 的 `EnableState`（[`rust/src/mmu.rs#L13`](../rust/src/mmu.rs#L13)）。
- ✅ `GameBoyEmulator` 是 opaque handle，Dart 端不會直接持有 Rust 記憶體。
- 🟡 ROM 來源目前是「`_shouldReadRomBytes` + `bytes` + `path`」的組合：bool 加兩個 nullable 共有八種組合，只有兩種合法，靠 `!` 補救。（[`lib/main.dart#L194-L196`](../lib/main.dart#L194-L196)）
- 🟡 `_loadingRom`、`_isRendering`、`_status`、`_emulatorSession` 是多個獨立旗標，彼此可以漂移；例如「正在載入」與「已有 ticker」可以同時成立。
- 🟡 `Mmu.banking_mode` 是 `u8`，註解寫著 `0 = ROM banking, 1 = RAM banking`，但 `2..=255` 也是合法值。（[`rust/src/mmu.rs#L36`](../rust/src/mmu.rs#L36)）
- ⬜ 尚未有 `RomSource` 或 `EmulatorState` 這類型別。

### 建議重構：RomSource

把「要用 bytes 還是 path」變成兩個型別，讓 `!` 與非法組合消失（**尚未實作，屬建議**）：

```dart
sealed class RomSource {
  const RomSource();
}

final class RomBytes extends RomSource {
  const RomBytes(this.bytes);

  final Uint8List bytes;
}

final class RomPath extends RomSource {
  const RomPath(this.path);

  final String path;
}
```

在檔案選擇器邊界解析一次：

```dart
RomSource? _parseRomSource(PlatformFile file) {
  if (_shouldReadRomBytes) {
    final bytes = file.bytes;
    if (bytes == null || bytes.isEmpty) {
      return null;
    }
    return RomBytes(bytes);
  }

  final path = file.path;
  if (path == null || path.isEmpty) {
    return null;
  }
  return RomPath(path);
}
```

之後的程式碼用 exhaustive switch，不再有 `bytes!` / `path!`：

```dart
final emulator = switch (source) {
  RomBytes(:final bytes) => await GameBoyEmulator.newInstance(romBytes: bytes),
  RomPath(:final path) => await GameBoyEmulator.newFromPath(path: path),
};
```

Rust 端同理，把 `banking_mode: u8` 換成 `enum BankingMode { Rom, Ram }`，把位址與週期換成 newtype（`Address(u16)`、`Cycles(u32)`），避免把「位址」和「值」混用。

### 設計層檢查清單

- [ ] 這個 `bool` 是否其實代表兩個以上的狀態？能不能改成 enum 或 sealed class？
- [ ] 這個 nullable 的 `null` 是合法狀態，還是只是「還沒想清楚」？
- [ ] 這個 `int` 有單位或範圍嗎？要不要用 newtype 區分？
- [ ] 這個物件能不能被建構成「A 成立但 B 不成立」的非法組合？
- [ ] 邊界輸入是否只解析一次，之後都拿 domain type？
- [ ] 新增的狀態是否讓某個 `switch` 不再 exhaustive？

### 這一層的限制

設計問題無法被 analyzer 自動抓出來，只能靠 review 與重構。這也是它最便宜、卻最常被跳過的原因。

---

## 第 2 層：Compiler / type

**目的：防止空值、未處理錯誤、借用錯誤。**

這一層由語言與編譯器保證。原則是：能用型別系統表達的約束，就不要留給執行期檢查。

### Dart：null safety 與 exhaustive switch

- Dart 是 sound null safety：`String` 和 `String?` 是不同型別，`null` 不會偷偷流進非 nullable 的位置。
- `!` 不是轉型，而是「我在這裡斷言它不是 null」；斷言錯了就是 runtime crash。
- `sealed class` + `switch` 由編譯器檢查 exhaustive，少一個 case 就編譯失敗。
- Dart 沒有 checked exceptions，所以「未處理錯誤」要靠慣例補：domain error 用 `sealed` 的結果型別表達；例外只留給程式設計錯誤；UI 最外層可以有唯一一個 catch-all 邊界。

目前 `lib/` 只剩 4 個 `!`：

| 位置 | 為什麼存在 | 能不能消除 |
| --- | --- | --- |
| [`main.dart#L195`](../lib/main.dart#L195)、[`L196`](../lib/main.dart#L196) | ROM 來源的非法組合 | 可以，改用第 1 層的 `RomSource` |
| [`main.dart#L213`](../lib/main.dart#L213) | `_lastTick` 是 mutable field，promotion 不生效 | 可以，先複製到 local 再判空 |
| [`main.dart#L549`](../lib/main.dart#L549) | `_status` 在 `if (_status != null)` 後被使用 | 可以，同上 |

`_lastTick` 的消除方式：

```dart
final lastTick = _lastTick;
if (lastTick == null) {
  _lastTick = elapsed;
  return;
}
final delta = elapsed - lastTick;
```

`_status` 同理，先把 field 複製到 local，再用 local 判空與顯示。這樣不需要 `!`，也不會有「判空後欄位被改」的縫隙。

### Rust：ownership、`Result`、`unsafe`

- borrow checker 讓 use-after-free、資料競爭、迭代中修改等問題在編譯期失敗；這是 Dart 沒有的保護。
- `Option<T>` 表達「可能沒有」，`Result<T, E>` 表達「可能失敗」；`?` 讓錯誤往上傳，而不是吞掉。
- `unwrap()` / `expect()` 是「我在這裡斷言不會失敗」；正式路徑應改成 `?`、`ok_or()`、或明確的 `match`。
- `unsafe` 區塊是編譯器保護的破口，必須有 `// SAFETY:` 說明為什麼成立。

目前 Rust 端：

- 25 個 `#[test]`，`cargo test` 全數通過。
- 手寫程式碼中有 6 個 `unsafe` 區塊（`gameboy.rs` 3、`mmu.rs` 2、`lib.rs` 1；`joypad.rs` 已完全移除 raw pointer 與 `unsafe`），另外 7 個在產生的 `frb_generated.rs`。
- 手寫正式路徑的 `unwrap()` 已清零（先前 `api.rs` 音訊鎖 3 處與 `gameboy.rs` `load_rom()` 1 處均已改為安全錯誤處理）；僅剩測試程式碼與 generated 區塊內的 `unwrap()`。
- [`rust/src/lib.rs#L33-L40`](../rust/src/lib.rs#L33-L40) 的 Android FFI 初始化同時有 `unsafe` 與 `std::mem::forget`；後者是刻意的 lifetime 延長，但需要 `// SAFETY:` 與 leak 說明，否則下一個人不知道能不能改。

### 這一層的限制

- Dart 沒有 checked exceptions，`catch` 的完整性只能靠 lint 與設計補。
- Rust 的 `unsafe` 區塊一旦成立，borrow checker 就不再保護；`mem::forget`、raw pointer、FFI 都屬於這類。
- 編譯器只能保證「型別與記憶體安全」，不能保證邏輯正確；那是第 4 層的工作。

---

## 第 3 層：靜態檢查

**目的：防止壞 pattern、unsafe、依賴問題。**

這一層用工具掃描「編譯得過但一看就知道有問題」的程式碼。完整規則與例外政策見 [`lint-policy.md`](lint-policy.md)。

### Dart / Flutter

[`analysis_options.yaml`](../analysis_options.yaml) 明確列出 131 條規則（另外繼承 `package:flutter_lints/flutter.yaml`），再加上 analyzer 的 strict 模式：

| 機制 | 攔截的東西 |
| --- | --- |
| `strict-casts` / `strict-inference` / `strict-raw-types` | 隱式轉型、模糊推斷、raw type |
| `unused_import` / `unused_local_variable` / `unused_element` / `dead_code`（error） | 改一半的程式碼、死碼 |
| `avoid_dynamic_calls` | 用 `dynamic` 繞過型別 |
| `unawaited_futures` / `discarded_futures` | 放生 Future |
| `avoid_catches_without_on_clauses` / `avoid_catching_errors` | 無型別 catch、亂接 Error |
| `use_build_context_synchronously` | async 之後誤用 `BuildContext` |
| `directives_ordering` / `require_trailing_commas` / `eol_at_end_of_file` | 風格漂移 |

驗證指令：

```bash
dart format --output=none --set-exit-if-changed lib
flutter analyze --fatal-infos --fatal-warnings
```

目前 baseline 是 **0 issues**。`--fatal-infos --fatal-warnings` 不能省，否則 info 等級的 lint 不會讓 CI 失敗。

### Rust

[`rust/Cargo.toml`](../rust/Cargo.toml) 有兩組設定：

- `[lints.rust]`：`unsafe_op_in_unsafe_fn`、`missing_debug_implementations` 等。
- `[lints.clippy]`：`dbg_macro`、`todo` 設為 `deny`，避免 AI 留下除錯輸出或未完成的佔位符。

```bash
cargo clippy --manifest-path rust/Cargo.toml --all-targets -- -D warnings
```

目前 `cargo clippy --manifest-path rust/Cargo.toml --all-targets -- -D warnings` 已是 **0 warning**（原先未使用的 `crossbeam` 依賴與既有 warning 均已清零），`dbg!` / `todo!` 也會直接失敗，已具備納入 CI blocking 的條件。

### 依賴問題

- Dart：`depend_on_referenced_packages`、`implementation_imports` 會抓「用了沒宣告」與「繞過公開 API」。
- Rust：已移除先前未使用的 `crossbeam` 依賴。
- 尚未設定：`cargo deny`（license / duplicate / advisory）、`cargo audit`、Dependabot。這些屬於第 3 層的延伸，可排入後續補齊。

### unsafe 的靜態防線

目前只有 `unsafe_op_in_unsafe_fn`。建議再加 `clippy::undocumented_unsafe_blocks`，強制每個 `unsafe` 區塊都有 `// SAFETY:` 說明；這件事要和第 2 層的 unsafe 盤點一起做，不能只開 lint 而不補文件。

### 這一層的限制

- 產生程式碼（`lib/src/rust/**`、`frb_generated.rs`）被排除，所以 lint 不會保護 generated 區域；那些區域只能靠重新產生與測試。
- lint 只能抓「已知的壞 pattern」，抓不到邏輯錯誤；而且規則太多會讓人想加 `ignore`，所以 [lint-policy.md](lint-policy.md) 才要明定例外政策。

---

## 第 4 層：行為驗證

**目的：防止邏輯錯、回歸、效能退化。**

這一層回答「程式碼真的做對事嗎」。目前本 repo 的測試分布在 Dart 與 Rust 兩邊。

### 現有測試

| 類型 | 位置 | 內容 | 指令 |
| --- | --- | --- | --- |
| Dart unit | `test/input_mask_test.dart` | 按鍵 bitmask 順序、多鍵組合 | `flutter test` |
| Dart widget | `test/widget_test.dart` | 首頁殼層渲染 | `flutter test` |
| Dart integration | `integration_test/simple_test.dart` | 實機／模擬器上的首頁 | `flutter test integration_test`（需裝置） |
| Rust unit | `rust/src/*.rs` 的 `#[cfg(test)]` | Joypad 中斷、FF00 row、Serial、APU wave RAM、CPU opcode 載入、音訊重取樣 | `cargo test` |

目前數字：`flutter test` 6 passed、`cargo test` 56 passed（另有 `rom_runner` 的 `dmg-acid2` / `cgb-acid2` 像素比對）。

### 效能基準

模擬器的效能預算寫在程式裡：

- 一幀 16,743 µs（約 59.73 Hz）。（[`lib/main.dart#L53`](../lib/main.dart#L53)）
- 最多追趕 4 幀，避免一次補太多造成卡頓。（[`lib/main.dart#L54`](../lib/main.dart#L54)）
- 手機顯示降到 33,333 µs（30 fps）。（[`lib/main.dart#L55`](../lib/main.dart#L55)）

目前沒有 benchmark，也沒有效能門檻；也就是說，第 4 層對「效能退化」還沒有真正的防線。

### 缺口與優先順序

| 優先 | 項目 | 為什麼 |
| --- | --- | --- |
| P0 | 每個 bug fix 先補一個 failing test | 沒有測試的回歸會再發生 |
| P0 | 本機 pre-push 跑 `flutter test` + `cargo test` | test/ 不上傳，CI 跑不到 Dart 測試 |
| P1 | 更多 PPU golden test：擴大固定 ROM／輸入比對（目前已內建 `dmg-acid2` / `cgb-acid2`） | 模擬器最常見的回歸在畫面 |
| P1 | `cargo bench`（criterion）量 `step_frame` / PPU | 建立效能 baseline 才能談退化 |
| P2 | `proptest` / `cargo fuzz` 打 MMU、CPU、ROM header | 模擬器輸入空間大，適合 property-based |
| P2 | ROM conformance（Blargg、mooneye 等可合法散布的 test ROM） | 比單元測試更接近真實硬體行為 |

### 這個專案的關鍵取捨

依專案規則，`test/`、`integration_test/`、`test_driver/` 不上傳，所以 **GitHub Actions 跑不到 Dart 測試**。這代表 Dart 測試目前是「本機閘門」，不是 CI 閘門。Rust 的 `#[cfg(test)]` 測試在 `rust/src/` 內，會跟著原始碼上傳。

目前的架構與取捨如下：

1. **維持本機 Dart 測試**：`flutter test` 留在本機，靠 pre-push 與開發者自律把關。
2. **Rust 測試已納入 CI（目前做法）**：`.github/workflows/code-quality.yml` 的 `rust clippy / test` job 已於 Linux 安裝 `libasound2-dev`、`libudev-dev`、`pkg-config` 後執行 `cargo clippy` 與 `cargo test`。
3. **區域網路／self-hosted runner**：把 `test/` 放在 runner 上，不進 repo；維運成本最高，目前未採用。

### 行為驗證的定義

- **Bug fix**：先寫出會失敗的 test，再修到 green。
- **Refactor**：不改行為，測試必須全綠；若測試不足，先補測試再重構。
- **效能相關變更**：附上修改前後的數據（frame time、`cargo bench`），不能只說「變快了」。
- **模擬器時序變更**：附上對應的 test ROM 或 frame 比對結果。

---

## 第 5 層：CI 硬閘

**目的：Agent 交到爛 PR 都 merge 不到。**

前四層再怎麼完整，只要 merge 按鈕不受它們約束，就只是建議。這一層要把「通過檢查」變成 merge 的必要條件。

### 目前已有的 CI

[`code-quality.yml`](../.github/workflows/code-quality.yml) 在 push `main`、PR、手動觸發時平行執行兩個 job：

1. **`analyze / format`（Flutter）**：
   - `flutter pub get`
   - `dart format --output=none --set-exit-if-changed lib`
   - `flutter analyze --fatal-infos --fatal-warnings`
2. **`rust clippy / test`（Rust）**：
   - 安裝 `libasound2-dev`、`libudev-dev`、`pkg-config`（Linux 上 `cpal` 與 `gilrs` 編譯所需）
   - `cargo clippy --manifest-path rust/Cargo.toml --all-targets -- -D warnings`
   - `cargo test --manifest-path rust/Cargo.toml`

Workflow 使用 `permissions: contents: read`、20 分鐘 timeout 與 `concurrency` 自動取消舊 run，沒有 `continue-on-error`，也不會用 `|| true` 吞失敗。

### 讓它成為「硬閘」：GitHub 設定清單

這些設定不在 repo 裡，必須在 GitHub 上做；沒有做，CI 綠燈仍然可以 merge。

- [ ] 在 **Settings → Rules → Rulesets**（或 Branches → Branch protection rules）保護 `main`。
- [ ] 開啟 **Require a pull request before merging**。
- [ ] 開啟 **Require status checks to pass**，選擇 `analyze / format` 與 `rust clippy / test`（workflow：`Code quality`）。
- [ ] 開啟 **Require branches to be up to date before merging**，避免「用舊 base 跑綠」。
- [ ] 開啟 **Block force pushes** 與 **Restrict deletions**。
- [ ] 不要給 agent 帳號 **bypass** 權限；必要時連 admin 也不允許繞過。
- [ ] 需要人工審核時，開啟 **Require approvals**，並設定 **Dismiss stale approvals**。
- [ ] 不要替 agent 開 auto-merge；或至少讓 auto-merge 只在前述 required checks 通過後生效。

小提醒：required check 必須先至少成功跑過一次，GitHub 的選單才找得到它。

### repo 內可以再補的檔案

| 檔案 | 作用 |
| --- | --- |
| `.github/CODEOWNERS` | 指定品質檔案（`analysis_options.yaml`、workflow、`rust/Cargo.toml`）的 owner，變更時強制 review |
| `.github/pull_request_template.md` | 把下面的 PR checklist 變成 template，agent 開 PR 時必須填 |
| `.github/dependabot.yml` | 定期更新 Actions / pub / cargo 依賴，把依賴問題變成 PR 而不是事故 |
| workflow pin SHA | 目前 `actions/checkout@v4`、`subosito/flutter-action@v2` 用 tag；高安全需求可 pin 到 commit SHA |

### CI 衛生規則

- 不要用 `continue-on-error: true` 讓檢查「假通過」。
- 不要在 CI 裡用 `|| true`、`set +e` 之類的寫法吞掉 exit code。
- 每個 job 都要有 `timeout-minutes`，避免卡死佔用 runner。
- 可以加 `concurrency` 讓同一 PR 的舊 run 自動取消。
- 新增檢查時，先問「它屬於哪一層」；如果答不出來，通常表示它不該是 merge 條件。

### 這一層目前的缺口

| 缺口 | 影響 | 下一步 |
| --- | --- | --- |
| Branch protection 未寫進 repo | CI 綠仍可能被 merge | 依上方清單設定 |
| Flutter 測試不在 CI | Dart 測試仍靠本機執行（`cargo test` 已納入 CI） | 見第 4 層的三個選項 |
| 沒有 required review | agent 可自己 approve 自己 | CODEOWNERS + require approvals |
| Actions 用 tag 而非 SHA | supply chain 風險 | pin SHA（可選） |

---

## 分層責任矩陣

下表是「問題主要該由哪一層負責」，不是目前覆蓋率；實際覆蓋率看上面的狀態表。

| 問題 | 第 1 層設計 | 第 2 層編譯器 | 第 3 層靜態檢查 | 第 4 層行為驗證 | 第 5 層 CI |
| --- | --- | --- | --- | --- | --- |
| 非法狀態（loading + error） | ✅ 主要 | — | — | 可能抓到 | — |
| 空值 `!` / `null` | ✅ 從設計消除 | ✅ 主要 | 🟡 部分 | — | — |
| 吞錯 / 未處理錯誤 | ✅ 結果型別 | 🟡 語言無 checked exception | ✅ 主要 | 🟡 錯誤路徑測試 | — |
| 壞 pattern / 死碼 | — | — | ✅ 主要 | — | ✅ 執行 |
| 邏輯錯 / 回歸 | — | — | — | ✅ 主要 | 🟡 若有測試 |
| 效能退化 | — | — | — | ✅ benchmark | 🟡 若有門檻 |
| 依賴漏洞 / 未使用依賴 | — | — | 🟡 部分 | — | ✅ `cargo deny` / audit |
| 爛 PR 被 merge | — | — | — | — | ✅ 主要 |

## PR 檢查清單（給 agent 與 reviewer）

- [ ] 新增的狀態用 sealed class / enum 表達，沒有新增「bool + nullable」的非法組合。
- [ ] 沒有新增 `!`、`late`、無型別 `catch`；若必須，於 PR 說明理由。
- [ ] `dart format` 沒有 diff。
- [ ] `flutter analyze --fatal-infos --fatal-warnings` 是 0 issues。
- [ ] `flutter test` 與 `cargo test` 全綠（本機）。
- [ ] 行為變更附上對應測試；bug fix 先有 failing test。
- [ ] 效能敏感路徑（`step_frame`、PPU、frame pacing）附上數據。
- [ ] 新增依賴有說明用途；沒有留下未使用的依賴。
- [ ] CI 的 required check 為綠，且不是用 bypass 通過。

## 目前狀態與下一步

| 層 | 現在 | 下一個動作 |
| --- | --- | --- |
| 1 | `BankingMode` / `CartridgeMapper` / `ConsoleMode` / `SpeedMode` 等已用 enum；Dart ROM 來源與 emulator 狀態仍有獨立欄位組合 | 重構 `RomSource`、`EmulatorState` |
| 2 | null safety 與 borrow checker 已開；4 個 `!`、6 個手寫 unsafe | 消除 4 個 `!`；補 `// SAFETY:` |
| 3 | Dart 0 issues；Rust clippy (`-D warnings`) 0 warnings（均已進 CI）；`dbg!` / `todo!` 已 deny | 加 `cargo deny` / audit；評估是否將 `cargo fmt --check` 進 CI |
| 4 | Dart 6 tests、Rust 56 tests（已進 CI）、`rom_runner` 42 Blargg + `dmg-acid2` & `cgb-acid2` 0 pixel 差異（詳見 [`測試策略.md`](測試策略.md)） | 加 criterion bench、pre-push |
| 5 | Flutter (`analyze / format`) + Rust (`rust clippy / test`) CI | 設 branch protection（勾選上述兩個 check）與 CODEOWNERS |

## 維護這份文件

- 新增任何檢查、測試、CI job 時，先標明它屬於哪一層，再更新上面的狀態表。
- 狀態只能是 ✅ / 🟡 / ⬜，並寫出「還缺什麼」；不要用「大致完成」。
- 這份文件是品質架構的入口；規則細節放 [`lint-policy.md`](lint-policy.md)，不要在這裡複製貼上。
