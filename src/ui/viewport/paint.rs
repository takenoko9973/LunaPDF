use eframe::egui::{Color32, Pos2, Rect, Shape, Stroke, TextureHandle, Ui};

use super::PageViewport;
use crate::domain::document::{PageRect, RenderedTile, SearchMatch, TileSpec};
use crate::domain::selection::{
    PagePoint, PageQuad, TextPageSnapshot, for_each_selection_quad, selected_glyphs,
};

impl PageViewport {
    // =================================================================
    // ページタイルと検索結果の描画
    // =================================================================
    /// ページ相対のラスタ位置に1つのタイルを描画する。
    pub(crate) fn paint_tile(
        ui: &Ui,
        page_screen_rect: Rect,
        texture: &TextureHandle,
        tile: &RenderedTile,
    ) {
        let tile_rect = screen_rect_for_tile(page_screen_rect, tile);
        ui.painter().image(
            texture.id(),
            tile_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    /// 論理的なテキスト選択を変更せず、検索ジオメトリを描画する。
    pub(crate) fn paint_search_matches(
        ui: &Ui,
        screen_rect: Rect,
        bounds: PageRect,
        matches: &[SearchMatch],
        selected_match: Option<usize>,
    ) {
        for (match_index, search_match) in matches.iter().enumerate() {
            // 別の色で Enter 選択中の結果を見えるようにしつつ、他のヒットは
            // 文書全体の検索コンテキストとして残す。
            let selected = selected_match == Some(match_index);
            let (fill, stroke) = if selected {
                (
                    Color32::from_rgba_unmultiplied(255, 185, 30, 96),
                    Color32::from_rgb(220, 120, 0),
                )
            } else {
                (
                    Color32::from_rgba_unmultiplied(80, 170, 255, 72),
                    Color32::from_rgb(35, 110, 210),
                )
            };
            for quad in &search_match.quads {
                paint_quad(
                    ui,
                    screen_rect,
                    bounds,
                    *quad,
                    fill,
                    Stroke::new(1.5, stroke),
                );
            }
        }
    }

    // =================================================================
    // ドラッグ選択範囲の描画
    // =================================================================
    pub(super) fn paint_drag_preview(
        ui: &Ui,
        screen_rect: Rect,
        bounds: PageRect,
        text_snapshot: &TextPageSnapshot,
        start: PagePoint,
        current: PagePoint,
    ) {
        let Some(selected) = selected_glyphs(&text_snapshot.glyphs, start, current) else {
            return;
        };
        for_each_selection_quad(selected, |quad| {
            paint_quad(
                ui,
                screen_rect,
                bounds,
                quad,
                Color32::from_rgba_unmultiplied(255, 210, 0, 56),
                Stroke::NONE,
            );
        });
    }
}

// =================================================================
// 検索・選択・リンクの Quad 描画
// =================================================================
pub(super) fn paint_quad(
    ui: &Ui,
    screen_rect: Rect,
    bounds: PageRect,
    quad: PageQuad,
    fill: Color32,
    stroke: Stroke,
) {
    let points = [
        screen_point_from_page(quad.upper_left, screen_rect, bounds),
        screen_point_from_page(quad.upper_right, screen_rect, bounds),
        screen_point_from_page(quad.lower_right, screen_rect, bounds),
        screen_point_from_page(quad.lower_left, screen_rect, bounds),
    ];
    let quad_rect = Rect::from_points(&points);
    // 線幅とアンチエイリアスで境界付近に残る画素も描画する。
    if ui
        .clip_rect()
        .intersects(quad_rect.expand(stroke.width / 2.0 + 1.0))
    {
        ui.painter()
            .add(Shape::convex_polygon(points.to_vec(), fill, stroke));
    }
}

// =================================================================
// タイルと PDF ページの座標投影
// =================================================================
/// ラスタタイルのデバイスピクセル範囲を正規化されたページ画面座標へ対応付ける。
pub(crate) fn screen_rect_for_tile(page_rect: Rect, tile: &RenderedTile) -> Rect {
    tile_rect_for_page(
        page_rect,
        tile.page_pixel_width,
        tile.page_pixel_height,
        tile.spec,
    )
}

/// 要求と描画で同じタイル境界を使うため、ピクセル位置を正規化してからページ寸法を掛ける。
pub(crate) fn tile_rect_for_page(
    page_rect: Rect,
    page_pixel_width: u32,
    page_pixel_height: u32,
    spec: TileSpec,
) -> Rect {
    let page_pixel_width = page_pixel_width as f32;
    let page_pixel_height = page_pixel_height as f32;
    let x0 = spec.pixel_x as f32 / page_pixel_width;
    let y0 = spec.pixel_y as f32 / page_pixel_height;
    let x1 = (spec.pixel_x + spec.pixel_width) as f32 / page_pixel_width;
    let y1 = (spec.pixel_y + spec.pixel_height) as f32 / page_pixel_height;
    Rect::from_min_max(
        Pos2::new(
            page_rect.left() + page_rect.width() * x0,
            page_rect.top() + page_rect.height() * y0,
        ),
        Pos2::new(
            page_rect.left() + page_rect.width() * x1,
            page_rect.top() + page_rect.height() * y1,
        ),
    )
}

pub(super) fn page_point_from_screen(
    position: Pos2,
    screen_rect: Rect,
    bounds: PageRect,
) -> PagePoint {
    // ポインタ位置を描画済みページの端でクランプし、ウィジェットのすぐ外で終わるドラッグも
    // 有効な PDF 選択点に対応付けられるようにする。
    let x = position.x.clamp(screen_rect.left(), screen_rect.right());
    let y = position.y.clamp(screen_rect.top(), screen_rect.bottom());
    let normalized_x = (x - screen_rect.left()) / screen_rect.width();
    let normalized_y = (y - screen_rect.top()) / screen_rect.height();
    PagePoint::new(
        bounds.x0 + normalized_x * bounds.width(),
        bounds.y0 + normalized_y * bounds.height(),
    )
}

pub(super) fn screen_point_from_page(
    point: PagePoint,
    screen_rect: Rect,
    bounds: PageRect,
) -> Pos2 {
    let normalized_x = (point.x - bounds.x0) / bounds.width();
    let normalized_y = (point.y - bounds.y0) / bounds.height();
    Pos2::new(
        screen_rect.left() + normalized_x * screen_rect.width(),
        screen_rect.top() + normalized_y * screen_rect.height(),
    )
}
