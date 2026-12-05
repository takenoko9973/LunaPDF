use super::chrome::{THUMBNAIL_MAX_HEIGHT, THUMBNAIL_MAX_WIDTH};
use super::navigation::{single_page_centered_offset, single_page_geometry};
use super::*;
use crate::render::tiles::TileGrid;
use crate::ui::viewport::{screen_rect_for_tile, tile_rect_for_page};

// =================================================================
// 描画条件ごとのタイルキャッシュ
// =================================================================
#[derive(Default)]
pub(super) struct TileCache {
    by_identity: HashMap<TileRenderIdentity, HashMap<TileSpec, CachedTile>>,
}

impl TileCache {
    pub(super) fn insert(&mut self, key: TileCacheKey, tile: CachedTile) {
        self.by_identity
            .entry(TileRenderIdentity::from_key(key))
            .or_default()
            .insert(key.spec, tile);
    }

    pub(super) fn remove(&mut self, key: &TileCacheKey) {
        let identity = TileRenderIdentity::from_key(*key);
        if let std::collections::hash_map::Entry::Occupied(mut entry) =
            self.by_identity.entry(identity)
        {
            entry.get_mut().remove(&key.spec);
            if entry.get().is_empty() {
                entry.remove();
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.by_identity.clear();
    }

    pub(super) fn contains_key(&self, key: &TileCacheKey) -> bool {
        self.get(key).is_some()
    }

    pub(super) fn get(&self, key: &TileCacheKey) -> Option<&CachedTile> {
        self.by_identity
            .get(&TileRenderIdentity::from_key(*key))?
            .get(&key.spec)
    }

    #[cfg(debug_assertions)]
    pub(super) fn get_mut(&mut self, key: &TileCacheKey) -> Option<&mut CachedTile> {
        self.by_identity
            .get_mut(&TileRenderIdentity::from_key(*key))?
            .get_mut(&key.spec)
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = TileCacheKey> + '_ {
        self.by_identity
            .iter()
            .flat_map(|(identity, tiles)| tiles.keys().map(|spec| identity.tile_key(*spec)))
    }

    #[cfg(debug_assertions)]
    pub(super) fn values(&self) -> impl Iterator<Item = &CachedTile> {
        self.by_identity.values().flat_map(HashMap::values)
    }

    #[cfg(debug_assertions)]
    pub(super) fn len(&self) -> usize {
        self.by_identity.values().map(HashMap::len).sum()
    }

    fn provisional_tile_keys(
        &self,
        identity: TileRenderIdentity,
        screen_rect: Rect,
        clip_rect: Rect,
    ) -> Vec<TileCacheKey> {
        let Some(cached) = self.by_identity.get(&identity) else {
            return Vec::new();
        };
        closest_provisional_tile_keys(
            Some(identity),
            cached.iter().filter_map(|(spec, cached)| {
                screen_rect_for_tile(screen_rect, &cached.tile)
                    .intersects(clip_rect)
                    .then_some(identity.tile_key(*spec))
            }),
        )
    }
}

// =================================================================
// タイル・サムネイル・テキストのキャッシュキー
// =================================================================
impl TileCacheKey {
    pub(super) fn from_request(document_id: u64, request: &TileRequest) -> Self {
        Self {
            document_id,
            page_index: request.page_index,
            zoom_bits: request.zoom.to_bits(),
            pixels_per_point_bits: request.pixels_per_point.to_bits(),
            rotation_quarter_turns: 0,
            spec: request.spec,
            revision: request.expected_revision,
        }
    }

    pub(super) fn from_tile(document_id: u64, tile: &RenderedTile) -> Self {
        Self {
            document_id,
            page_index: tile.page_index,
            zoom_bits: tile.zoom.to_bits(),
            pixels_per_point_bits: tile.pixels_per_point.to_bits(),
            rotation_quarter_turns: 0,
            spec: tile.spec,
            revision: tile.revision,
        }
    }
}

impl ThumbnailCacheKey {
    pub(super) fn for_page(document_id: u64, page_index: usize, revision: u64) -> Self {
        Self {
            document_id,
            page_index,
            max_pixel_width: THUMBNAIL_MAX_WIDTH,
            max_pixel_height: THUMBNAIL_MAX_HEIGHT,
            revision,
        }
    }

    pub(super) fn from_thumbnail(document_id: u64, thumbnail: &RenderedThumbnail) -> Self {
        Self {
            document_id,
            page_index: thumbnail.page_index,
            max_pixel_width: thumbnail.max_pixel_width,
            max_pixel_height: thumbnail.max_pixel_height,
            revision: thumbnail.revision,
        }
    }

    pub(super) fn from_request(document_id: u64, request: &ThumbnailRequest) -> Self {
        Self {
            document_id,
            page_index: request.page_index,
            max_pixel_width: request.max_pixel_width,
            max_pixel_height: request.max_pixel_height,
            revision: request.expected_revision,
        }
    }
}

impl TextSnapshotKey {
    pub(super) fn from_snapshot(snapshot: &TextPageSnapshot) -> Self {
        Self {
            page_index: snapshot.page_index,
            revision: snapshot.revision,
        }
    }

    pub(super) fn from_request(request: &TextSnapshotRequest) -> Self {
        Self {
            page_index: request.page_index,
            revision: request.expected_revision,
        }
    }
}

// =================================================================
// 表示中とページ切り替え先のタイル要求
// =================================================================
/// 1 ページに必要なラスタータイルを列挙し、表示優先度を割り当てる。
pub(super) fn tile_requests_for_page(
    tab: &DocumentTab,
    page_index: usize,
    bounds: crate::domain::document::PageRect,
    page_screen_rect: Rect,
    visible_viewport: Rect,
    pixels_per_point: f32,
) -> Option<Vec<TileRequest>> {
    let scale = tab.view.zoom * pixels_per_point;
    let grid = TileGrid::new(bounds, scale)?;
    let prioritized_specs = prioritized_tile_specs(grid, page_screen_rect, visible_viewport)?;
    let revision = tab.info.as_ref()?.revision;
    let mut requests = Vec::with_capacity(prioritized_specs.len());
    for (spec, priority) in prioritized_specs {
        requests.push(TileRequest {
            page_index,
            zoom: tab.view.zoom,
            pixels_per_point,
            scale,
            generation: tab.tile_state.generation,
            expected_revision: revision,
            spec,
            priority,
        });
    }
    Some(requests)
}

/// 現在ページと 2 つの遷移ビューを並べ、ナビゲーション後に現れる範囲外の
/// 拡大隣接ページはラスタライズしない。
pub(super) fn single_page_tile_requests(
    tab: &DocumentTab,
    page_bounds: &[crate::domain::document::PageRect],
    page_index: usize,
    current_page_rect: Rect,
    visible_viewport: Rect,
    viewport_size: Vec2,
    pixels_per_point: f32,
) -> Vec<TileRequest> {
    let Some(current_bounds) = page_bounds.get(page_index).copied() else {
        return Vec::new();
    };
    let mut requests = tile_requests_for_page(
        tab,
        page_index,
        current_bounds,
        current_page_rect,
        visible_viewport,
        pixels_per_point,
    )
    .unwrap_or_default();
    for request in &mut requests {
        if request.priority != RenderPriority::Visible {
            // スクロール方向にかかわらず、現在ページの 1 ビューポート余白を
            // どちらの隣接遷移範囲より先に完了させる。
            request.priority = RenderPriority::CurrentViewport;
        }
    }

    let horizontal_anchor = tab.view.single_center_anchor.unwrap_or(Vec2::splat(0.5)).x;
    if let Some(next_page) = page_index.checked_add(1)
        && let Some(bounds) = page_bounds.get(next_page).copied()
    {
        let mut next_requests = transition_tile_requests_for_page(
            tab,
            next_page,
            bounds,
            viewport_size,
            Vec2::new(horizontal_anchor, 0.0),
            pixels_per_point,
            RenderPriority::NextViewport,
        )
        .unwrap_or_default();
        requests.append(&mut next_requests);
    }
    if let Some(previous_page) = page_index.checked_sub(1)
        && let Some(bounds) = page_bounds.get(previous_page).copied()
    {
        let mut previous_requests = transition_tile_requests_for_page(
            tab,
            previous_page,
            bounds,
            viewport_size,
            Vec2::new(horizontal_anchor, 1.0),
            pixels_per_point,
            RenderPriority::PreviousViewport,
        )
        .unwrap_or_default();
        requests.append(&mut previous_requests);
    }
    requests
}

/// 端の遷移直後に見えるページ領域だけを要求する。
pub(super) fn transition_tile_requests_for_page(
    tab: &DocumentTab,
    page_index: usize,
    bounds: crate::domain::document::PageRect,
    viewport_size: Vec2,
    transition_anchor: Vec2,
    pixels_per_point: f32,
    priority: RenderPriority,
) -> Option<Vec<TileRequest>> {
    let geometry = single_page_geometry(bounds, tab.view.zoom, viewport_size);
    let offset = single_page_centered_offset(
        geometry.page_rect,
        transition_anchor,
        viewport_size,
        geometry.content_size,
    );
    let transition_viewport = Rect::from_min_size(offset.to_pos2(), viewport_size);
    let scale = tab.view.zoom * pixels_per_point;
    let grid = TileGrid::new(bounds, scale)?;
    let specs = tile_specs_intersecting_viewport(grid, geometry.page_rect, transition_viewport)?;
    let revision = tab.info.as_ref()?.revision;
    Some(
        specs
            .into_iter()
            .map(|spec| TileRequest {
                page_index,
                zoom: tab.view.zoom,
                pixels_per_point,
                scale,
                generation: tab.tile_state.generation,
                expected_revision: revision,
                spec,
                priority,
            })
            .collect(),
    )
}

// =================================================================
// 表示範囲に入るタイルの座標と優先度
// =================================================================
/// ラスター処理を可視領域とその周囲ちょうど 1 ビューポートに制限する。
pub(super) fn prioritized_tile_specs(
    grid: TileGrid,
    page_rect: Rect,
    visible_viewport: Rect,
) -> Option<Vec<(TileSpec, RenderPriority)>> {
    let margin = visible_viewport.size();
    let request_viewport =
        Rect::from_min_max(visible_viewport.min - margin, visible_viewport.max + margin);
    let specs = tile_specs_intersecting_viewport(grid, page_rect, request_viewport)?;
    Some(
        specs
            .into_iter()
            .map(|spec| {
                let tile_rect =
                    tile_rect_for_page(page_rect, grid.pixel_width(), grid.pixel_height(), spec);
                (spec, tile_priority(tile_rect, visible_viewport))
            })
            .collect(),
    )
}

/// 要求された論理ページ領域と交差するタイルだけを列挙する。
pub(super) fn tile_specs_intersecting_viewport(
    grid: TileGrid,
    page_rect: Rect,
    request_viewport: Rect,
) -> Option<Vec<TileSpec>> {
    let requested_page_rect = page_rect.intersect(request_viewport);
    if !requested_page_rect.is_positive() {
        return Some(Vec::new());
    }
    let min_x = logical_edge_to_pixel(
        requested_page_rect.left(),
        page_rect.left(),
        page_rect.width(),
        grid.pixel_width(),
        false,
    )?;
    let min_y = logical_edge_to_pixel(
        requested_page_rect.top(),
        page_rect.top(),
        page_rect.height(),
        grid.pixel_height(),
        false,
    )?;
    let max_x = logical_edge_to_pixel(
        requested_page_rect.right(),
        page_rect.left(),
        page_rect.width(),
        grid.pixel_width(),
        true,
    )?;
    let max_y = logical_edge_to_pixel(
        requested_page_rect.bottom(),
        page_rect.top(),
        page_rect.height(),
        grid.pixel_height(),
        true,
    )?;
    let specs = grid.specs_in_pixel_rect(min_x, min_y, max_x, max_y)?;
    Some(
        specs
            .into_iter()
            .filter(|spec| {
                tile_rect_for_page(page_rect, grid.pixel_width(), grid.pixel_height(), *spec)
                    .intersects(request_viewport)
            })
            .collect(),
    )
}

/// 論理ページの端を、ページ内で上限を設けたデバイスピクセル端へ変換する。
pub(super) fn logical_edge_to_pixel(
    value: f32,
    page_start: f32,
    logical_extent: f32,
    pixel_extent: u32,
    round_up: bool,
) -> Option<u32> {
    if !value.is_finite() || !page_start.is_finite() || logical_extent <= 0.0 {
        return None;
    }
    let scaled = (value - page_start) / logical_extent * pixel_extent as f32;
    if !scaled.is_finite() {
        return None;
    }
    // 外向き丸めで、論理先読み矩形が触れるすべての端ピクセル（右端・下端の
    // 部分タイルを含む）を含める。
    let rounded = if round_up {
        scaled.ceil()
    } else {
        scaled.floor()
    };
    Some(rounded.clamp(0.0, pixel_extent as f32) as u32)
}

pub(super) fn tile_priority(tile_rect: Rect, visible_viewport: Rect) -> RenderPriority {
    if tile_rect.intersects(visible_viewport) {
        return RenderPriority::Visible;
    }
    // 右/下は連続表示とズーム単一ページのどちらでも通常の読み進め方向であり、
    // 左/上は低い順位として残す。
    if tile_rect.top() >= visible_viewport.bottom() || tile_rect.left() >= visible_viewport.right()
    {
        RenderPriority::NextViewport
    } else {
        RenderPriority::PreviousViewport
    }
}

// =================================================================
// タイル結果の有効性と画素データの取り込み
// =================================================================
/// 表示中の文書状態に属しているラスターだけを受け入れる。
///
/// ワーカーは進行中の MuPDF 描画をキャンセルできないため、結果が GPU テクスチャを
/// 割り当てる前に 4 つの同一性要素をすべて確認する。
pub(super) fn tile_result_is_current(
    is_visible: bool,
    key: TileCacheKey,
    result_generation: u64,
    current_generation: u64,
    current_revision: Option<u64>,
    wanted_tiles: &HashSet<TileCacheKey>,
) -> bool {
    is_visible
        && result_generation == current_generation
        && current_revision == Some(key.revision)
        && wanted_tiles.contains(&key)
}

/// 検証済み RGBA ピクセルを egui にコピーし、ワーカー転送用の割り当てを解放する。
pub(super) fn take_rgba_image(pixels_rgba: &mut Vec<u8>, size: [usize; 2]) -> egui::ColorImage {
    // `Vec::clear` では GPU/サムネイルキャッシュ予算全体まで CPU 上に保持し続ける。
    // 割り当てを移動して取り出し、egui のコピー後に破棄できるようにする。
    let transferred_pixels = std::mem::take(pixels_rgba);
    egui::ColorImage::from_rgba_unmultiplied(size, &transferred_pixels)
}

// =================================================================
// キャッシュ済みタイルと暫定タイルの描画
// =================================================================
pub(super) fn paint_page_tiles(
    ui: &egui::Ui,
    screen_rect: Rect,
    page_index: usize,
    tab: &mut DocumentTab,
    gpu_lru: &mut WeightedLruCache<TileCacheKey, ()>,
) {
    let clip_rect = ui.clip_rect();
    let page_intersects_clip = screen_rect.intersects(clip_rect);
    if page_intersects_clip {
        ui.painter()
            .rect_filled(screen_rect, 2.0, Color32::from_gray(245));
    }
    let tile_state = &mut tab.tile_state;
    let mut exact_visible_total = 0;
    let mut exact_visible_cached = 0;
    for key in tile_state
        .visible
        .iter()
        .filter(|key| key.page_index == page_index)
    {
        exact_visible_total += 1;
        exact_visible_cached += usize::from(tile_state.cache.contains_key(key));
    }
    let exact_visible_already_complete =
        exact_visible_total > 0 && exact_visible_cached == exact_visible_total;
    let provisional_keys = if !page_intersects_clip || exact_visible_already_complete {
        Vec::new()
    } else {
        tile_state
            .last_complete_tile_identities
            .get(&page_index)
            .copied()
            .filter(|identity| {
                tab.info
                    .as_ref()
                    .is_some_and(|info| info.revision == identity.revision)
            })
            .map(|identity| {
                tile_state
                    .cache
                    .provisional_tile_keys(identity, screen_rect, clip_rect)
            })
            .unwrap_or_default()
    };
    let mut provisional_painted = false;
    for key in provisional_keys {
        let retained = gpu_lru.touch(&key);
        if retained && let Some(cached) = tile_state.cache.get(&key) {
            // PageViewport は正規化ページ空間を介してデバイスピクセルを対応付けるため、
            // ここでは古い DPI でも安全で、下で正確なタイルに置き換えられる。
            PageViewport::paint_tile(ui, screen_rect, &cached.texture, &cached.tile);
            provisional_painted = true;
        }
    }

    let mut exact_keys = tile_state
        .wanted
        .iter()
        .filter(|key| key.page_index == page_index)
        .copied()
        .collect::<Vec<_>>();
    exact_keys.sort_by_key(|key| (key.spec.pixel_y, key.spec.pixel_x));

    #[cfg(debug_assertions)]
    let mut exact_visible_painted_count = 0;
    let mut exact_available = false;
    for key in exact_keys {
        let retained = gpu_lru.touch(&key);
        if retained && let Some(cached) = tile_state.cache.get(&key) {
            if screen_rect_for_tile(screen_rect, &cached.tile).intersects(clip_rect) {
                PageViewport::paint_tile(ui, screen_rect, &cached.texture, &cached.tile);
            }
            exact_available = true;
            #[cfg(debug_assertions)]
            if tile_state.visible.contains(&key) {
                exact_visible_painted_count += 1;
                // 先読みタイルが遷移に使われた後の再訪は、別の先読み利用ではなく
                // 通常のキャッシュヒットとして扱う。
                if let Some(cached) = tile_state.cache.get_mut(&key) {
                    cached.was_prefetched = false;
                }
            }
        }
    }
    #[cfg(debug_assertions)]
    {
        let exact_visible_complete =
            exact_visible_total > 0 && exact_visible_painted_count == exact_visible_total;
        tab.render_performance.note_paint(
            page_index,
            tab.view.zoom,
            provisional_painted,
            exact_visible_painted_count > 0,
            exact_visible_complete,
            Instant::now(),
        );
    }

    if page_intersects_clip && !provisional_painted && !exact_available {
        ui.painter().text(
            screen_rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("Rendering page {}…", page_index + 1),
            egui::TextStyle::Body.resolve(ui.style()),
            Color32::DARK_GRAY,
        );
    }
}

/// 最後に可視領域を完成させた同一性から、現在もキャッシュに残るタイルだけを選ぶ。
///
/// 中間倍率の部分的なキャッシュは、より現在倍率に近くても遷移の土台にしない。欠けた
/// 領域が背景へ抜けるため、最後に成立した表示を優先する。
pub(super) fn closest_provisional_tile_keys(
    complete_identity: Option<TileRenderIdentity>,
    cached_keys: impl Iterator<Item = TileCacheKey>,
) -> Vec<TileCacheKey> {
    let Some(complete_identity) = complete_identity else {
        return Vec::new();
    };
    let mut selected = cached_keys
        .filter(|key| complete_identity == TileRenderIdentity::from_key(*key))
        .collect::<Vec<_>>();
    selected.sort_by_key(|key| (key.spec.pixel_y, key.spec.pixel_x));
    selected
}

impl TileRenderIdentity {
    pub(super) fn from_key(key: TileCacheKey) -> Self {
        Self {
            document_id: key.document_id,
            page_index: key.page_index,
            zoom_bits: key.zoom_bits,
            pixels_per_point_bits: key.pixels_per_point_bits,
            rotation_quarter_turns: key.rotation_quarter_turns,
            revision: key.revision,
        }
    }

    fn tile_key(self, spec: TileSpec) -> TileCacheKey {
        TileCacheKey {
            document_id: self.document_id,
            page_index: self.page_index,
            zoom_bits: self.zoom_bits,
            pixels_per_point_bits: self.pixels_per_point_bits,
            rotation_quarter_turns: self.rotation_quarter_turns,
            revision: self.revision,
            spec,
        }
    }
}

impl PrototypeApp {
    // =================================================================
    // 追い出されたタイルとサムネイルの除去
    // =================================================================
    pub(super) fn remove_evicted_gpu_tiles(&mut self, evicted: Vec<(TileCacheKey, ())>) {
        for (key, ()) in evicted {
            if let Some(document) = self
                .documents
                .iter_mut()
                .find(|document| document.document_id == key.document_id)
            {
                document.tile_state.cache.remove(&key);
            }
        }
    }

    pub(super) fn remove_evicted_thumbnails(&mut self, evicted: Vec<(ThumbnailCacheKey, ())>) {
        for (key, ()) in evicted {
            if let Some(document) = self
                .documents
                .iter_mut()
                .find(|document| document.document_id == key.document_id)
            {
                document.thumbnails.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache_tile(cache: &mut TileCache, pixel_x: u32) -> TileCacheKey {
        let tile = RenderedTile {
            page_index: 0,
            zoom: 1.0,
            pixels_per_point: 1.0,
            #[cfg(debug_assertions)]
            scale: 1.0,
            generation: 0,
            revision: 0,
            spec: TileSpec {
                pixel_x,
                pixel_y: 0,
                pixel_width: 512,
                pixel_height: 512,
            },
            page_pixel_width: 1024,
            page_pixel_height: 512,
            pixels_rgba: Vec::new(),
            bounds: crate::domain::document::PageRect {
                x0: 0.0,
                y0: 0.0,
                x1: 1024.0,
                y1: 512.0,
            },
            #[cfg(debug_assertions)]
            render_time: Duration::ZERO,
            #[cfg(debug_assertions)]
            physical_memory_bytes: None,
        };
        let key = TileCacheKey::from_tile(1, &tile);
        let texture = egui::Context::default().load_texture(
            "test tile",
            egui::ColorImage::filled([1, 1], Color32::WHITE),
            egui::TextureOptions::default(),
        );
        cache.insert(
            key,
            CachedTile {
                tile,
                texture,
                #[cfg(debug_assertions)]
                was_prefetched: false,
            },
        );
        key
    }

    #[test]
    fn removing_the_last_tile_reclaims_its_identity() {
        let mut cache = TileCache::default();
        let first = cache_tile(&mut cache, 0);
        let last = cache_tile(&mut cache, 512);
        let identity = TileRenderIdentity::from_key(first);

        cache.remove(&first);
        assert!(!cache.contains_key(&first));
        assert!(cache.contains_key(&last));

        cache.remove(&last);
        assert!(!cache.by_identity.contains_key(&identity));
    }

    #[test]
    fn provisional_tiles_exclude_tiles_outside_the_clip_rect() {
        let mut cache = TileCache::default();
        let visible = cache_tile(&mut cache, 0);
        cache_tile(&mut cache, 512);
        let identity = TileRenderIdentity::from_key(visible);
        let page = Rect::from_min_size(Pos2::new(20.0, 30.0), Vec2::new(512.0, 256.0));
        let clip = Rect::from_min_size(Pos2::new(200.0, 100.0), Vec2::new(50.0, 50.0));

        assert_eq!(cache.provisional_tile_keys(identity, page, clip), [visible]);
    }

    #[test]
    fn rgba_upload_releases_the_worker_transfer_allocation() {
        let mut pixels_rgba = Vec::with_capacity(64);
        pixels_rgba.extend_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);

        let image = take_rgba_image(&mut pixels_rgba, [2, 1]);

        assert_eq!(image.pixels.len(), 2);
        assert!(pixels_rgba.is_empty());
        assert_eq!(pixels_rgba.capacity(), 0);
    }

    #[test]
    fn render_result_requires_visible_tab_and_current_document_state() {
        let key = TileCacheKey {
            document_id: 1,
            page_index: 3,
            zoom_bits: 1.0_f32.to_bits(),
            pixels_per_point_bits: 1.0_f32.to_bits(),
            rotation_quarter_turns: 0,
            spec: TileSpec {
                pixel_x: 0,
                pixel_y: 0,
                pixel_width: 512,
                pixel_height: 512,
            },
            revision: 4,
        };
        let wanted = HashSet::from([key]);

        assert!(tile_result_is_current(true, key, 8, 8, Some(4), &wanted));
        assert!(!tile_result_is_current(false, key, 8, 8, Some(4), &wanted));
        assert!(!tile_result_is_current(true, key, 7, 8, Some(4), &wanted));
    }

    #[test]
    fn tile_requests_and_cache_keys_separate_display_density() {
        let spec = TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        };
        let request_1x = TileRequest {
            page_index: 0,
            zoom: 1.0,
            pixels_per_point: 1.0,
            scale: 1.0,
            generation: 1,
            expected_revision: 0,
            spec,
            priority: RenderPriority::Visible,
        };
        let request_2x = TileRequest {
            pixels_per_point: 2.0,
            scale: 2.0,
            ..request_1x
        };

        assert_ne!(request_1x.scale, request_2x.scale);
        assert_ne!(
            TileCacheKey::from_request(1, &request_1x),
            TileCacheKey::from_request(1, &request_2x)
        );
    }

    #[test]
    fn provisional_tiles_keep_the_last_complete_identity_over_a_nearer_partial_identity() {
        let spec = TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        };
        let base = TileCacheKey {
            document_id: 1,
            page_index: 2,
            zoom_bits: 1.0_f32.to_bits(),
            pixels_per_point_bits: 1.0_f32.to_bits(),
            rotation_quarter_turns: 0,
            spec,
            revision: 4,
        };
        let complete_identity = TileRenderIdentity::from_key(base);
        let complete_second_tile = TileCacheKey {
            spec: TileSpec {
                pixel_x: 512,
                ..spec
            },
            ..base
        };
        let prefetched_tile = TileCacheKey {
            spec: TileSpec {
                pixel_x: 1024,
                ..spec
            },
            ..base
        };
        let nearer_partial_key = TileCacheKey {
            zoom_bits: 1.4_f32.to_bits(),
            ..base
        };
        let cached_keys = vec![
            base,
            complete_second_tile,
            prefetched_tile,
            nearer_partial_key,
            TileCacheKey {
                zoom_bits: 1.4_f32.to_bits(),
                spec: TileSpec {
                    pixel_x: 512,
                    ..spec
                },
                ..base
            },
            TileCacheKey {
                zoom_bits: 1.49_f32.to_bits(),
                revision: 3,
                ..base
            },
        ];

        let selected =
            closest_provisional_tile_keys(Some(complete_identity), cached_keys.into_iter());

        assert_eq!(selected.len(), 3);
        assert!(
            selected
                .iter()
                .all(|key| key.zoom_bits == 1.0_f32.to_bits() && key.revision == 4)
        );
        assert!(selected.contains(&prefetched_tile));
    }

    #[test]
    fn provisional_tiles_accept_an_old_density_but_reject_an_old_revision() {
        let spec = TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        };
        let old_density = TileCacheKey {
            document_id: 1,
            page_index: 2,
            zoom_bits: 1.0_f32.to_bits(),
            pixels_per_point_bits: 1.25_f32.to_bits(),
            rotation_quarter_turns: 0,
            spec,
            revision: 4,
        };
        let old_revision = TileCacheKey {
            revision: 3,
            ..old_density
        };

        let selected = closest_provisional_tile_keys(
            Some(TileRenderIdentity::from_key(old_density)),
            vec![old_density, old_revision].into_iter(),
        );

        assert_eq!(selected, vec![old_density]);
    }

    #[test]
    fn huge_page_requests_stay_bounded_to_three_viewports() {
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 10_000.0,
            y1: 10_000_000.0,
        };
        let grid = TileGrid::new(bounds, 16.0).unwrap();
        let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(10_000.0, 10_000_000.0));
        let visible = Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 800.0));

        let requested = prioritized_tile_specs(grid, page_rect, visible).unwrap();

        assert_eq!(requested.len(), 63 * 50);
    }

    #[test]
    fn landscape_fit_page_requests_the_rightmost_tile() {
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 1_280.0,
            y1: 720.0,
        };
        let page_rect = Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::new(960.0, 540.0));
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 580.0));

        let (grid, specs) = requested_right_edge(bounds, 0.75, 1.25, page_rect, viewport);
        let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

        assert_eq!(
            rightmost.pixel_x + rightmost.pixel_width,
            grid.pixel_width()
        );
        assert_eq!(
            tile_rect_for_page(
                page_rect,
                grid.pixel_width(),
                grid.pixel_height(),
                *rightmost
            )
            .right(),
            page_rect.right()
        );
    }

    #[test]
    fn fit_page_right_edge_handles_nonzero_page_and_layout_origins() {
        let bounds = crate::domain::document::PageRect {
            x0: 100.25,
            y0: 200.5,
            x1: 1_300.75,
            y1: 900.5,
        };
        let page_rect = Rect::from_min_size(Pos2::new(137.0, 41.0), Vec2::new(900.375, 525.0));
        let viewport = Rect::from_min_size(Pos2::new(100.0, 0.0), Vec2::new(980.0, 620.0));

        let (grid, specs) = requested_right_edge(bounds, 0.75, 1.5, page_rect, viewport);
        let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

        assert_eq!(
            rightmost.pixel_x + rightmost.pixel_width,
            grid.pixel_width()
        );
        assert_eq!(
            tile_rect_for_page(
                page_rect,
                grid.pixel_width(),
                grid.pixel_height(),
                *rightmost
            )
            .right(),
            page_rect.right()
        );
    }

    #[test]
    fn square_and_portrait_fit_pages_keep_their_right_edges() {
        for (width, height) in [(700.0, 700.0), (600.0, 900.0)] {
            let bounds = crate::domain::document::PageRect {
                x0: 0.0,
                y0: 0.0,
                x1: width,
                y1: height,
            };
            let zoom = (760.0_f32 / width).min(560.0_f32 / height);
            let page_size = Vec2::new(width * zoom, height * zoom);
            let page_rect = Rect::from_center_size(Pos2::new(400.0, 300.0), page_size);
            let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));

            let (grid, specs) = requested_right_edge(bounds, zoom, 2.0, page_rect, viewport);
            let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

            assert_eq!(
                rightmost.pixel_x + rightmost.pixel_width,
                grid.pixel_width()
            );
            assert_eq!(
                tile_rect_for_page(
                    page_rect,
                    grid.pixel_width(),
                    grid.pixel_height(),
                    *rightmost
                )
                .right(),
                page_rect.right()
            );
        }
    }

    #[test]
    fn enlarged_landscape_page_does_not_request_every_tile() {
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 8_000.0,
            y1: 4_500.0,
        };
        let grid = TileGrid::new(bounds, 2.0).unwrap();
        let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(16_000.0, 9_000.0));
        let viewport = Rect::from_min_size(Pos2::new(4_000.0, 2_000.0), Vec2::new(1_000.0, 700.0));

        let requested = prioritized_tile_specs(grid, page_rect, viewport).unwrap();
        let full_grid_count = grid
            .specs_in_pixel_rect(0, 0, grid.pixel_width(), grid.pixel_height())
            .unwrap()
            .len();

        assert!(requested.len() < full_grid_count);
    }

    #[test]
    fn adjacent_enlarged_page_prefetches_only_the_transition_viewport() {
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 10_000.0,
        };
        let grid = TileGrid::new(bounds, 1.0).unwrap();
        let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 10_000.0));
        let transition_viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 400.0));

        let requested =
            tile_specs_intersecting_viewport(grid, page_rect, transition_viewport).unwrap();

        assert_eq!(requested.len(), 1);
        assert_eq!(requested[0].pixel_y, 0);
    }

    #[test]
    fn prefetched_tile_becomes_visible_when_viewport_reaches_it() {
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 2_000.0,
        };
        let grid = TileGrid::new(bounds, 1.0).unwrap();
        let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 2_000.0));
        let first_view = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 400.0));
        let later_view = Rect::from_min_size(Pos2::new(0.0, 500.0), Vec2::new(100.0, 400.0));

        let first = prioritized_tile_specs(grid, page_rect, first_view).unwrap();
        let later = prioritized_tile_specs(grid, page_rect, later_view).unwrap();
        let target = TileSpec {
            pixel_x: 0,
            pixel_y: 512,
            pixel_width: 100,
            pixel_height: 512,
        };

        assert_eq!(
            first.iter().find(|(spec, _)| *spec == target).unwrap().1,
            RenderPriority::NextViewport
        );
        assert_eq!(
            later.iter().find(|(spec, _)| *spec == target).unwrap().1,
            RenderPriority::Visible
        );
    }

    fn requested_right_edge(
        bounds: crate::domain::document::PageRect,
        zoom: f32,
        pixels_per_point: f32,
        page_rect: Rect,
        viewport: Rect,
    ) -> (TileGrid, Vec<TileSpec>) {
        let grid = TileGrid::new(bounds, zoom * pixels_per_point).unwrap();
        let specs = tile_specs_intersecting_viewport(grid, page_rect, viewport).unwrap();
        (grid, specs)
    }
}
