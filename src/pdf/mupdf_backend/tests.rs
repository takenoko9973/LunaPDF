use crate::domain::document::{TileRequest, TileSpec};

mod lifecycle;

pub(super) fn tile_request(
    page_index: usize,
    scale: f32,
    generation: u64,
    revision: u64,
) -> TileRequest {
    tile_request_with_spec(
        page_index,
        scale,
        generation,
        revision,
        TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 400,
            pixel_height: 300,
        },
    )
}

pub(super) fn tile_request_with_spec(
    page_index: usize,
    scale: f32,
    generation: u64,
    revision: u64,
    spec: TileSpec,
) -> TileRequest {
    TileRequest {
        page_index,
        zoom: scale,
        pixels_per_point: 1.0,
        scale,
        generation,
        expected_revision: revision,
        spec,
        priority: crate::domain::document::RenderPriority::Visible,
    }
}
