use std::ops::Range;
use std::rc::Rc;

use crate::domain::document::{PageAnchor, PageRect};

// 16論理ピクセルにすると100%表示でページ境界が見やすくなり、
// 文書のジオメトリをGUIテーマのウィジェット間隔に結び付けずに済む。
pub(crate) const PAGE_GAP: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PagePlacement {
    pub(crate) page_index: usize,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl PagePlacement {
    pub(crate) fn bottom(self) -> f32 {
        self.y + self.height
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ContinuousLayout {
    placements: Vec<PagePlacement>,
    content_width: f32,
    total_height: f32,
}

impl ContinuousLayout {
    /// 1つのズーム率とビューポート幅に対する文書空間のページ配置を計算する。
    pub(crate) fn new(page_bounds: &[PageRect], zoom: f32, viewport_width: f32) -> Self {
        let mut y = PAGE_GAP;
        let mut placements = Vec::with_capacity(page_bounds.len());
        for (page_index, bounds) in page_bounds.iter().enumerate() {
            let width = bounds.width() * zoom;
            let height = bounds.height() * zoom;
            let x = ((viewport_width - width) / 2.0).max(0.0);
            placements.push(PagePlacement {
                page_index,
                x,
                y,
                width,
                height,
            });
            y += height + PAGE_GAP;
        }

        Self {
            placements,
            content_width: viewport_width,
            total_height: y,
        }
    }

    pub(crate) fn total_height(&self) -> f32 {
        self.total_height
    }

    pub(crate) fn placement(&self, page_index: usize) -> Option<PagePlacement> {
        self.placements.get(page_index).copied()
    }

    /// ビューポートと交差するページに、上限付きの先読み余白を加えて返す。
    pub(crate) fn visible_pages(&self, viewport: Range<f32>, prefetch_margin: f32) -> Range<usize> {
        let visible_start = (viewport.start - prefetch_margin).max(0.0);
        let visible_end = viewport.end + prefetch_margin;
        let start = self
            .placements
            .partition_point(|placement| placement.bottom() < visible_start);
        let end = self
            .placements
            .partition_point(|placement| placement.y <= visible_end);
        start..end
    }

    pub(crate) fn page_at_y(&self, y: f32) -> Option<usize> {
        let insertion = self
            .placements
            .partition_point(|placement| placement.bottom() < y);
        self.placements
            .get(insertion)
            .map(|placement| placement.page_index)
    }

    /// 文書位置をページと2軸の正規化オフセットとして取得する。
    pub(crate) fn anchor_at(&self, x: f32, y: f32) -> Option<PageAnchor> {
        let page_index = self.page_at_y(y)?;
        let placement = self.placement(page_index)?;
        let page_x_fraction = ((x - placement.x) / placement.width).clamp(0.0, 1.0);
        let page_y_fraction = ((y - placement.y) / placement.height).clamp(0.0, 1.0);
        Some(PageAnchor {
            page_index,
            page_x_fraction,
            page_y_fraction,
        })
    }

    /// アンカーをビューポート中央に配置するスクロールオフセットを返す。
    pub(crate) fn centered_offset(
        &self,
        anchor: PageAnchor,
        viewport_width: f32,
        viewport_height: f32,
    ) -> Option<(f32, f32)> {
        let placement = self.placement(anchor.page_index)?;
        let document_x = placement.x + placement.width * anchor.page_x_fraction;
        let document_y = placement.y + placement.height * anchor.page_y_fraction;
        let desired_x = document_x - viewport_width / 2.0;
        let desired_y = document_y - viewport_height / 2.0;
        let maximum_x = (self.content_width - viewport_width).max(0.0);
        let maximum_y = (self.total_height - viewport_height).max(0.0);
        Some((
            desired_x.clamp(0.0, maximum_x),
            desired_y.clamp(0.0, maximum_y),
        ))
    }
}

#[derive(Default)]
pub(crate) struct ContinuousLayoutCache {
    revision: Option<u64>,
    page_count: usize,
    widest_page: f32,
    layout: Option<(f32, f32, Rc<ContinuousLayout>)>,
}

impl ContinuousLayoutCache {
    pub(crate) fn get(
        &mut self,
        page_bounds: &[PageRect],
        revision: u64,
        zoom: f32,
        viewport_width: f32,
    ) -> (f32, Rc<ContinuousLayout>) {
        if self.revision != Some(revision) || self.page_count != page_bounds.len() {
            self.revision = Some(revision);
            self.page_count = page_bounds.len();
            self.widest_page = page_bounds
                .iter()
                .map(|bounds| bounds.width())
                .fold(0.0_f32, f32::max);
            self.layout = None;
        }
        let content_width = viewport_width.max(self.widest_page * zoom + PAGE_GAP * 2.0);
        if let Some((cached_zoom, cached_width, layout)) = &self.layout
            && *cached_zoom == zoom
            && *cached_width == content_width
        {
            return (content_width, Rc::clone(layout));
        }
        let layout = Rc::new(ContinuousLayout::new(page_bounds, zoom, content_width));
        self.layout = Some((zoom, content_width, Rc::clone(&layout)));
        (content_width, layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: f32, height: f32) -> PageRect {
        PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: width,
            y1: height,
        }
    }

    #[test]
    fn cache_reuses_equal_effective_width_and_rebuilds_for_each_layout_input() {
        let mut cache = ContinuousLayoutCache::default();
        let bounds = [page(100.0, 200.0)];
        let (_, initial) = cache.get(&bounds, 1, 1.0, 80.0);
        let (_, unchanged) = cache.get(&bounds, 1, 1.0, 120.0);
        assert!(Rc::ptr_eq(&initial, &unchanged));

        let (_, wider) = cache.get(&bounds, 1, 1.0, 160.0);
        assert_eq!(wider.placement(0).unwrap().x, 30.0);

        let (_, zoomed) = cache.get(&bounds, 1, 2.0, 160.0);
        assert_eq!(zoomed.placement(0).unwrap().height, 400.0);

        let (width, revised) = cache.get(&[page(120.0, 300.0)], 2, 2.0, 160.0);
        assert_eq!(width, 272.0);
        assert_eq!(revised.placement(0).unwrap().height, 600.0);
    }

    #[test]
    fn placement_accumulates_variable_page_heights_and_centers_width() {
        let first_page = page(100.0, 200.0);
        let second_page = page(200.0, 100.0);
        let zoom = 2.0;
        let viewport_width = 600.0;
        let first_height = first_page.height() * zoom;
        let second_height = second_page.height() * zoom;
        let second_page_y = PAGE_GAP + first_height + PAGE_GAP;
        let expected_total_height = second_page_y + second_height + PAGE_GAP;
        let layout = ContinuousLayout::new(&[first_page, second_page], zoom, viewport_width);

        assert_eq!(
            layout.placement(0).unwrap().x,
            (viewport_width - first_page.width() * zoom) / 2.0
        );
        assert_eq!(layout.placement(0).unwrap().y, PAGE_GAP);
        assert_eq!(
            layout.placement(1).unwrap().x,
            (viewport_width - second_page.width() * zoom) / 2.0
        );
        assert_eq!(layout.placement(1).unwrap().y, second_page_y);
        assert_eq!(layout.total_height(), expected_total_height);
    }

    #[test]
    fn visible_range_excludes_distant_pages_and_includes_prefetch() {
        let page_height = 100.0;
        let pages = vec![page(100.0, page_height); 10];
        let layout = ContinuousLayout::new(&pages, 1.0, 200.0);
        let page_stride = page_height + PAGE_GAP;
        let third_page_y = PAGE_GAP + 2.0 * page_stride;
        let viewport = (third_page_y + page_height * 0.25)..(third_page_y + page_height * 0.75);

        assert_eq!(layout.visible_pages(viewport.clone(), 0.0), 2..3);
        assert_eq!(layout.visible_pages(viewport, page_stride), 1..4);
    }

    #[test]
    fn page_lookup_maps_page_gap_to_the_following_page() {
        let page_height = 100.0;
        let layout = ContinuousLayout::new(&[page(100.0, page_height); 2], 1.0, 200.0);
        let first_page_top = PAGE_GAP;
        let first_page_bottom = first_page_top + page_height;
        let second_page_top = first_page_bottom + PAGE_GAP;
        let gap_middle = first_page_bottom + PAGE_GAP / 2.0;

        assert_eq!(
            layout.page_at_y(first_page_top + page_height / 2.0),
            Some(0)
        );
        assert_eq!(layout.page_at_y(gap_middle), Some(1));
        assert_eq!(
            layout.page_at_y(second_page_top + page_height / 2.0),
            Some(1)
        );
    }

    #[test]
    fn centered_anchor_survives_zoom_with_the_same_page_fraction() {
        let pages = vec![page(100.0, 200.0); 3];
        let before = ContinuousLayout::new(&pages, 2.0, 500.0);
        let anchor = before.anchor_at(325.0, 548.0).unwrap();
        let after = ContinuousLayout::new(&pages, 4.0, 900.0);

        let (offset_x, offset_y) = after.centered_offset(anchor, 400.0, 200.0).unwrap();
        let restored = after.anchor_at(offset_x + 200.0, offset_y + 100.0).unwrap();

        assert_eq!(restored.page_index, anchor.page_index);
        assert!((restored.page_x_fraction - anchor.page_x_fraction).abs() < 0.001);
        assert!((restored.page_y_fraction - anchor.page_y_fraction).abs() < 0.001);
    }
}
