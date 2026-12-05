# PDF キーボードナビゲーション仕様

この文書は矢印キー操作の正式仕様である。矢印キー操作の実装経路と、合成イベントで検証する既存テストを示す。GUI／OS の実機入力は未検証である。

## 操作軸とキー割り当て

連続表示と単ページ表示で同じ規則を使う。現在のPDFページの表示幅と実際のviewport幅を比較して横方向を判定し、表示高さとviewport高さを比較して縦方向を判定する。横と縦は独立しており、倍率の値だけでは判定しない。

| キー | 操作軸 | ページ遷移方向 | 遷移先の表示開始位置 | 実装状況 |
| --- | --- | --- | --- | --- |
| ← | 横 | 前ページ | 右端 | 実装確認 |
| → | 横 | 次ページ | 左端 | 実装確認 |
| ↑ | 縦 | 前ページ | 下端 | 実装確認 |
| ↓ | 縦 | 次ページ | 上端 | 実装確認 |
| PageUp | 既存のページ操作 | 前ページ | 既存仕様を維持 | 実装確認 |
| PageDown | 既存のページ操作 | 次ページ | 既存仕様を維持 | 実装確認 |

## 押下と長押しの規則

「長押し」は、新しい押下から解放までを指す。修飾キーなしの押下と、その押下が所有するOSキーリピートだけをPDF操作に使い、1イベントにつき1回だけ処理する。

| 押し始めの状態 | 最初の押下 | 同じ長押しのリピート |
| --- | --- | --- |
| 操作軸でページが表示範囲に収まる | 前後1ページへ移動 | 各イベントで前後1ページへ移動可能 |
| 操作軸でページが表示範囲より大きく、進行方向の端ではない | ページ内をスクロール | ページ内をスクロールし、端で停止。ページを跨ぐには離して押し直す |
| 操作軸でページが表示範囲より大きく、進行方向の端である | 前後1ページへ移動 | 移動先のページ内だけをスクロールし、端で停止。それ以上ページを跨がない |

リピートごとに現在ページと実際のviewportを比較する。収まるページから大きいページへ着いた後は、同じ長押しでページ内をスクロールして端で停止する。大きいページを扱った長押しでは、移動先が小さいページでも再度ページを跨がない。先頭より前、末尾より後へは進まない。1回あたりのスクロール距離やOSキーリピートの時間は、この仕様では固定しない。

遷移時は操作軸の端から表示を始め、直交軸のページ内位置を可能な限り維持する。ページ端には既存のページ余白を含め、文書全体のスクロール上限に収める。

連続表示で矢印が選択したページは、通常の再描画や同じキー操作で表示領域先頭のページに上書きしない。小ページが複数見える場合や、文書先頭・末尾で位置が制限される場合も、選択ページとそのページに対するアンカーを保持する。ホイール、パン、スクロールバーなどが表示位置を変更したときや、PageUp／PageDown、ツールバー、検索などの別の移動操作が位置を所有したときは、既存のページ決定経路へ戻る。この保持状態は一時的な表示状態であり、保存形式を追加しない。

## フォーカスと入力の優先順位

- 検索欄、ページ番号欄、注釈コメント欄などでテキストを編集中は、文字編集側のキー操作を優先する。
- IMEの変換候補選択や文字列内のカーソル移動をPDF操作として横取りしない。
- メニュー、ポップアップ、モーダル、注釈エディター、候補ピッカーを優先する。入力先が不明なフォーカスにも入力側を譲る。
- 左右分割・上下分割のどちらでも、フォーカス中のPDFペインだけを操作する。
- Ctrl、Shift、Altなどの修飾キーを伴う矢印に、新しい割り当てを設けない。
- タブ、ペイン、表示モード、入力所有者、ウィンドウフォーカスの変更で長押しの所有状態を破棄する。その後に届くリピートは、新しい押下がない限り操作に使わない。

## 既存操作と座標の整合

PageUp／PageDown、ホイール、パン、自動スクロール、ツールバー、検索Enter、ズーム、IME、注釈の操作は維持する。メニューとツールバーの構築後に矢印の所有権を確認し、同フレームのPageUp／PageDown、ホイール、ポインター操作、明示的なパン、自動スクロールを優先する。同一フレームの二重処理を防ぐ。

連続表示のページ移動・アンカー復元は矢印より優先する。単ページ表示では復元した位置を開始位置として扱い、前フレームの遷移アンカーが残っていても押下・所有したリピートを受け付ける。端判定にはScrollArea処理前の位置を使い、平滑化スクロールがそのフレームで端に到達しても、押し始めから端だったとは扱わない。

ScrollAreaが確定した実際の可視サイズから上限を計算し、保存offsetと表示アンカーを同じ座標へ更新する。連続表示の矢印スクロールは選択ページの範囲に限定する。

現行実装の確認箇所：[src/app/navigation.rs](../../src/app/navigation.rs) の handle_arrow_navigation、set_page_index、jump_to_single_page_edge、[src/app/document_view.rs](../../src/app/document_view.rs) の central_panel、continuous_view、single_page_view、[src/app/navigation.rs](../../src/app/navigation.rs) の NavigationArrow、ArrowNavigationState、scroll_area_state_id、adjacent_page_index。

## 関連テスト

[src/app/tests/navigation.rs](../../src/app/tests/navigation.rs) の `arrow_navigation` で始まるテストは、合成入力をウィジェット経路に渡して操作を確認する。実行対象は `cargo test --locked --bin lunapdf arrow_navigation` で選べる。

| 観点 | テスト宣言の例 |
| --- | --- |
| 4方向の端停止と押し直し、fit 時のリピート、ページ位置の維持 | `arrow_navigation_overflow_hold_stops_and_repress_crosses_once_in_all_directions`、`arrow_navigation_fitted_axes_repeat_and_small_continuous_selection_survives_idle`、`arrow_navigation_axes_fit_independently_of_zoom` |
| テキスト入力、IME、モーダル、分割ペイン、リピートの所有権 | `arrow_navigation_preserves_focused_inputs_ime_popups_and_modals`、`arrow_navigation_targets_focused_split_pane_and_resets_held_owner`、`arrow_navigation_repeats_do_not_follow_mode_or_window_focus_changes` |
| ホイール・パン・保存位置の復元との競合 | `arrow_navigation_prioritizes_wheel_pan_and_restores_offsets_once`、`arrow_navigation_processes_one_press_once_per_frame` |
