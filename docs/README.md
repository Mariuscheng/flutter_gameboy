# 文件索引

`docs/` 放這個專案的所有品質與設計文件。根目錄的 [`README.md`](../README.md) 只保留專案入口、執行方式與快速指令。

## 五層品質防線

| 層次 | 防線 | 目的 | 狀態 |
| --- | --- | --- | --- |
| 1 | Codebase 設計 | 令錯誤狀態根本無法表達 | 🟡 部分 |
| 2 | Compiler / type | 防止空值、未處理錯誤、借用錯誤 | 🟡 部分 |
| 3 | 靜態檢查 | 防止壞 pattern、unsafe、依賴問題 | ✅ 已落地 |
| 4 | 行為驗證 | 防止邏輯錯、回歸、效能退化 | 🟡 部分（本機） |
| 5 | CI 硬閘 | Agent 交到爛 PR 都 merge 不到 | 🟡 部分 |

每一層的目的、在本 repo 的落地方式、現況與缺口，都寫在 [`quality-model.md`](quality-model.md)。

## 文件清單

| 文件 | 所屬層次 | 內容 |
| --- | --- | --- |
| [`架構.md`](架構.md) | 跨層（第 1 層與整體系統） | 系統拓樸、目錄對應、啟動／畫面／輸入／音訊資料流、跨平台差異、Game Boy Color (CGB) 支援設計與架構演進 |
| [`USB手把設計.md`](USB手把設計.md) | 第 1、4 層 | 桌面端 USB 手把支援（`gilrs` 平台隔離、雙來源按鍵合併、任意手把正規化與自訂映射） |
| [`網路連線設計.md`](網路連線設計.md) | 第 1、4 層 | NET 模擬器連線（`SerialBackend` 抽象、虛擬 Link Cable 時序、四層 Handshake 防異質模擬器誤連） |
| [`分工.md`](分工.md) | 跨層 | 四大分層職責邊界、模組明細、跨層變更指南、人與 A.I. 協作分工 |
| [`建置與開發.md`](建置與開發.md) | 跨層 | 環境需求、Cargokit 多平台建置、`flutter_rust_bridge` 重產綁定與常見排查 |
| [`測試策略.md`](測試策略.md) | 第 4 層 | Dart / Rust 測試、`rom/` 測試 ROM 結構與 `rom_runner` 執行方式、硬體測試基準 |
| [`quality-model.md`](quality-model.md) | 全部 | 五層防線總覽、各層現況、分層責任矩陣、PR checklist、下一步 |
| [`lint-policy.md`](lint-policy.md) | 第 3 層 | 131 條明確列出的 Dart lint 規則、例外政策、排除路徑與 Rust lint 設定 |

## 閱讀順序

1. 先看 [`架構.md`](架構.md) 與 [`分工.md`](分工.md)，掌握 Flutter / FFI / Rust 的整體結構、資料流與修改邊界。
2. 準備動手開發或重產 FFI 時看 [`建置與開發.md`](建置與開發.md)；執行驗證或跑 `rom/` 測試 ROM 時看 [`測試策略.md`](測試策略.md)。
3. 再看 [`quality-model.md`](quality-model.md) 的「總覽」與「目前狀態與下一步」，知道現在品質防線缺什麼。
4. 要改 lint 規則時看 [`lint-policy.md`](lint-policy.md)，不要直接改設定卻沒有更新政策。
5. 新增任何檢查、測試或 CI job 時，先問「它屬於哪一層」，再更新 `quality-model.md` 的狀態表。

## 快速指令

```bash
# 第 3 層：靜態檢查
dart format --output=none --set-exit-if-changed lib
flutter analyze --fatal-infos --fatal-warnings
cargo clippy --manifest-path rust/Cargo.toml --all-targets

# 第 4 層：行為驗證
flutter test
cargo test --manifest-path rust/Cargo.toml
```

## 維護規則

- 新文件一律放 `docs/`，不要散在專案根目錄。
- 每份文件開頭標明它屬於哪一層，或說明它是跨層的入口文件。
- 狀態只用 ✅ / 🟡 / ⬜，並寫出還缺什麼；不要用「大致完成」。
- 文件之間要互相連結：入口 → 細節 → 回到入口。
- 文件描述的指令必須實際可執行；改了指令就同步改文件，改了文件也要回頭驗證指令。
