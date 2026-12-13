# 開発環境

- コミットメッセージは `<type>: 日本語の要約` の形式に統一する（例: `fix: 印刷処理の終了状態を修正`）。Goal を設定して進める作業では、区切りのよい時点でコミットする。
- 既存文書・ユーザー提供文書を作業開始前に移動・改名しない。タスク外のユーザー文書や共有クリップボードを明示依頼なく読み書きしない。
- 既存 Docker image・container・volume・Cargo/sccache cache を明示依頼なく削除、prune、`down -v` で消去しない。
- ソースは Windows 側に置き、Windows ホストの `LIBCLANG_PATH` 依存を避けるため、Cargo のビルド・テスト・`Cargo.lock` 更新は原則 [verify.ps1](scripts/verify.ps1) または Dev Container 経由で行う。
- Dev Container へ手動で `exec` する場合は、名前を推測せず対象 checkout と稼働 workspace の実 `/workspace` bind mount source の一致を確認し、不一致または不明なら停止する（手順は [開発環境の運用手順](docs/development-workflow.md)）。文書だけの作業では Docker 照合不要。

## アーキテクチャと Rust コード構成

- 層の責務と依存方向は [アーキテクチャ](docs/specifications/architecture.md) に従う（層境界の自動検査は [check-layers.ps1](scripts/check-layers.ps1)）。
- `impl` や複数関数を持つモジュールでは、コンストラクタ（`new`、`with_defaults`、`open` 等）を先頭に置き、残りを具体的な機能・役割ごとにまとめる。可視性だけの区分や「内部ロジック」のような総称は避け、複数の役割がある場合は見出しコメントの上下を `// =================================================================` で囲む（単一役割の小さな型・モジュールは省略可）。
- `unsafe` は代替手段のない OS FFI に限り、不変条件を `// SAFETY:` に記す。テストでは標準ライブラリを優先する。
- 排他な操作状態・終了状態は、並列の `bool` や `Option` を増やさず、`enum` や状態構造体で表現する。

## 検証方針と仕様同期

- 変更に関係する最小の自動検査から始め、[検証マトリクス](docs/verification-matrix.md) に従って範囲を選ぶ（入口は [verify.ps1](scripts/verify.ps1)、個別検査は [check-docs.ps1](scripts/check-docs.ps1)・[check-layers.ps1](scripts/check-layers.ps1)）。
- `cargo check` は型・コンパイル検査であり実行時の動作確認ではない。実行済み・失敗・環境制約で未実施・実機未検証を区別して報告する。
- 実 GUI 起動・OS 入力・Computer Use・screen capture・OCR・画素判定は通常の検証手段にしない。明示的な依頼がある場合のみ実施し、GUI 未検証・実機未検証を成功扱いしない。
- 機能追加・仕様変更・不具合修正では [現行仕様の入口](docs/specifications/README.md) と関連仕様書を確認し、仕様変更・モジュール分割・テスト移設時は関連仕様書を同じコミットで同期して [check-docs.ps1](scripts/check-docs.ps1) で確認する。
- 特定作業時のみ参照: Dev Container やビルド環境操作・リリース時のバージョン更新は [開発環境の運用手順](docs/development-workflow.md)、明示的な GUI/性能実機受入時のみ [過去の検証事例](docs/validation-lessons.md) を読む。

## バージョン管理

- 通常の機能追加・修正では、リリースまたは version 更新の明示指示がない限り `Cargo.toml` の `[package].version` を上げない。
- About・Windows EXE・installer・portable に固定の version 値を重複して持たせず、リリース時は各配布物が同じ package version を使うことを確認する（更新手順は [開発環境の運用手順](docs/development-workflow.md)）。
