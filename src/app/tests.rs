use super::chrome::{
    PAGE_INPUT_MINIMUM_COLUMNS, page_number_id, page_number_input_columns, page_number_input_width,
    toolbar_singleline_text_edit,
};
use super::documents::{
    RESIDENT_MEMORY_SAMPLE_INTERVAL, document_save_blocks_close, oldest_suspendable_index,
    retain_visible_text_failures,
};
use super::events::{
    annotation_page_result_is_current, document_failure_message, mark_thumbnail_failed,
    text_snapshot_result_is_current,
};
use super::external_changes::find_same_folder_rename;
use super::navigation::{
    FIT_RENDER_DEBOUNCE_DELAY, consume_highlight_shortcut, consume_pdf_copy_event,
    text_edit_has_selection,
};
use super::rendering::tile_result_is_current;
use super::session::restored_runtime_layout;
use super::*;
use crate::domain::document::SearchPageResult;
use crate::domain::lifecycle::{ExternalPollAction, same_file_identity, state_after_document_info};
use crate::domain::selection::PagePoint;
use crate::domain::session::{
    DisplayMode as SessionDisplayMode, SessionEntry, SessionLayout, SessionState, SessionTab,
    SplitDirection as SessionSplitDirection, ZoomMode as SessionZoomMode,
};
use crate::domain::tabs::RestoredTabEntry;
use crate::pdf::read_document_version;
use crate::ui::annotation_editor::annotation_comment_id;
use crate::ui::icons::TOOLBAR_CONTROL_HEIGHT;
use eframe::egui::{MouseWheelUnit, TouchPhase};
use std::path::Path;

use crate::domain::annotation::{AnnotationId, AnnotationKind, AnnotationSummary};
use crate::domain::document::SearchMatch;
use crate::pdf::test_support::write_blank_pdf;

mod diagnostics;
mod external_changes;
mod navigation;
mod rendering;
mod search;
mod session_close;
mod settings;

// =================================================================
// 文書を開くワーカーの完了待ち
// =================================================================

fn finish_async_document_open(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].state == DocumentState::Opening && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.documents[0].state == DocumentState::Opening {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_ne!(app.documents[0].state, DocumentState::Opening);
    assert!(app.documents[0].info.is_some());
}

fn finish_async_document_opens(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app
        .documents
        .iter()
        .any(|document| document.state == DocumentState::Opening)
        && std::time::Instant::now() < deadline
    {
        app.receive_document_events(&context);
        if app
            .documents
            .iter()
            .any(|document| document.state == DocumentState::Opening)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        app.documents
            .iter()
            .all(|document| document.state != DocumentState::Opening)
    );
    assert!(app.documents.iter().all(|document| document.info.is_some()));
}

#[cfg(debug_assertions)]
fn wait_for_worker_events(app: &PrototypeApp, baseline: usize, additional: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0]
        .service
        .as_ref()
        .unwrap()
        .diagnostics_snapshot()
        .event
        < baseline.saturating_add(additional)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.documents[0]
            .service
            .as_ref()
            .unwrap()
            .diagnostics_snapshot()
            .event
            >= baseline.saturating_add(additional)
    );
}

// =================================================================
// ポインター入力イベント
// =================================================================

fn primary_pointer_events(position: Pos2, pressed: bool) -> Vec<Event> {
    vec![
        Event::PointerMoved(position),
        Event::PointerButton {
            pos: position,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        },
    ]
}

// =================================================================
// 検索とナビゲーションで使う複数ページの文書
// =================================================================

fn search_interaction_app(page_count: usize) -> (tempfile::TempDir, PrototypeApp) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("search-interaction.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 200.0,
    };
    app.documents[0].info = Some(DocumentInfo {
        path,
        page_bounds: vec![bounds; page_count],
        highlight_count: 0,
        can_save_incrementally: false,
        highlight_capability: crate::domain::document::HighlightCapability::Allowed,
        dirty: false,
        revision: 0,
        #[cfg(debug_assertions)]
        open_time: Duration::ZERO,
        #[cfg(debug_assertions)]
        physical_memory_bytes: None,
        version: crate::domain::document::DocumentVersion {
            identity_primary: 0,
            identity_secondary: 0,
            length: 0,
            modified: std::time::SystemTime::UNIX_EPOCH,
        },
    });
    (directory, app)
}

// =================================================================
// 注釈エディターの下書き
// =================================================================

fn install_annotation_editor_draft(app: &mut PrototypeApp, text: &str) {
    let document_id = app.documents[0].document_id;
    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: "original editor text".to_owned(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    let mut editor = AnnotationEditorState::from_summary(
        document_id,
        app.documents[0].info.as_ref().unwrap().revision,
        &annotation,
    );
    editor.buffer.contents = text.to_owned();
    app.annotation_editor = Some(editor);
}

// =================================================================
// ホイール入力イベント
// =================================================================

fn wheel_input(unit: MouseWheelUnit, modifiers: Modifiers) -> egui::RawInput {
    wheel_input_with_delta(unit, Vec2::new(0.0, -1.0), modifiers)
}

fn wheel_input_with_delta(
    unit: MouseWheelUnit,
    delta: Vec2,
    modifiers: Modifiers,
) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        events: vec![Event::MouseWheel {
            unit,
            delta,
            phase: TouchPhase::Move,
            modifiers,
        }],
        ..Default::default()
    }
}
