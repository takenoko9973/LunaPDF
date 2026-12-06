# 開発環境

- コミットメッセージは `<type>: 日本語の要約` の形式に統一する（例: `fix: 印刷処理の終了状態を修正`）。
- Goalを設定して進める作業では、各フェーズなど区切りのよい時点で変更をコミットする。
- 既存文書やユーザー提供文書を作業開始前に移動・改名しない。
- ソースは Windows のファイルシステムに置く。Windows ホストの `LIBCLANG_PATH` への依存を避けるため、Cargo のビルド・テスト・`Cargo.lock` 更新は原則として [verify.ps1](scripts/verify.ps1) または Dev Container 経由で行う。
- 既存のDev Container workspaceへ `exec` する場合は、先に対象checkoutの絶対パスと、稼働workspace containerの実際の /workspace bind mount source が同じcheckoutを指すことを確認する。Compose project・container・設定ファイルは実環境から特定し、名前を推測しない。mount元が不一致または不明ならcontainer内実行を止める。one-off containerの確認方法を含む手順は[開発環境の運用手順](docs/development-workflow.md)を参照する。文書だけの作業にはDocker照合を要求しない。
- タスクに含まれないユーザー文書を読み書きせず、共有クリップボードを明示依頼なく読み書きしない。既存Docker image・container・volume・Cargo/sccache cacheを、明示依頼なく削除、prune、または `down -v` で消去しない。
- Dev Container と Windows のビルド出力は分ける。

## アーキテクチャと Rust コード構成

- Domain（`src/domain/`）は `egui`、ファイル操作、JSON の読み書きから独立させる。Infrastructure は `src/pdf/`、`src/persistence/`、`src/platform/` に置く。描画計算（`src/render/`）は Domain 型のみを参照し `egui` に依存させない。UI は `src/ui/`、Application の調停処理は `src/app.rs` と `src/app/` に置く。Application が各層を組み合わせ、UI と Infrastructure は必要な Domain 型を参照する。責務と設計理由は[アーキテクチャ](docs/specifications/architecture.md)を参照する。
- `impl` や複数関数を持つモジュールでは、コンストラクタ（`new`、`with_defaults`、`open` など）を先頭に置き、残りを具体的な機能・役割ごとにまとめる。可視性だけの区分や「内部ロジック」のような総称による区分は避ける。
- 複数の機能・役割を持つ `impl` やモジュールは、具体的な見出しコメントの上下を `// =================================================================` で囲む。単一の役割を担う小さな型・モジュールには区切りを省ける。
- `unsafe` は代替手段のない OS FFI に限り、不変条件を `// SAFETY:` に記す。テストでは標準ライブラリを優先する。
- 排他な操作状態・終了状態は、並列の `bool` や `Option` を増やさず、`enum` や状態構造体で表現する。

## 検証方針

- 定型検証の入口は [scripts/verify.ps1](scripts/verify.ps1) とする。文書の相対リンク・テスト宣言・確認箇所のシンボルは [scripts/check-docs.ps1](scripts/check-docs.ps1)、層境界は [scripts/check-layers.ps1](scripts/check-layers.ps1) で個別に確認できる。
- 挙動・契約に関係する最小の自動検査から始め、必要性に応じて範囲を広げる。[検証マトリクス](docs/verification-matrix.md)にある変更種別ごとの目安を使い、全テスト・全ターゲット・release build・installer生成を毎回要求しない。
- `cargo check` は型・コンパイル検査であり、実行時の動作確認ではない。実行済み、失敗、環境制約で未実施、実機未検証を区別して報告する。
- 実GUI起動・OS入力・Computer Use・screen capture・OCR・画素判定は通常の検証手段にしない。ユーザーが当該GUI受入確認を明示的に依頼した場合だけ行い、GUI未検証と実機未検証を成功扱いしない。
- 機能追加・仕様変更・不具合修正では、[現行仕様の入口](docs/specifications/README.md)と関連仕様書を確認し、仕様変更時は同時に更新する。Dev Containerやbuild環境を操作する場合は[開発環境の運用手順](docs/development-workflow.md)を参照する。GUI実機受入または性能受入が明示された場合だけ、[過去の検証事例](docs/validation-lessons.md)の関連箇所を読む。
- モジュール分割やテスト移設では、[application.md](docs/specifications/application.md)、[architecture.md](docs/specifications/architecture.md)、[keyboard-navigation.md](docs/specifications/keyboard-navigation.md) の関連記述を同じコミットで同期し、`scripts/check-docs.ps1` で確認する。

## バージョン管理

- バージョンはリリースに合わせて更新し、唯一の管理元は `Cargo.toml` の `[package].version` とする。通常の機能追加・修正では、リリースまたは version 更新の明示的な指示がない限り、実装者は version を上げない。
- About、Windows EXE、installer、portable の version は package version を参照し、固定値を重複して持たせない。リリース時の `Cargo.toml`・`Cargo.lock` の更新と整合検証には [bump-version.ps1](scripts/bump-version.ps1) を使える。
- リリース時は、About 表示および Windows EXE、installer、portable の各配布物が同じ package version を使うことを確認する。
