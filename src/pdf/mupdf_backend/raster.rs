#[cfg(debug_assertions)]
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use mupdf::{Colorspace, Device, IRect, Matrix, Pixmap, Rect};

#[cfg(any(windows, test))]
use crate::domain::document::PageRect;
use crate::domain::document::{
    RenderedThumbnail, RenderedTile, TILE_EDGE_PIXELS, ThumbnailRequest, TileRequest, TileSpec,
};
#[cfg(any(windows, test))]
use crate::pdf::print_layout::PdfRotation;

#[cfg(debug_assertions)]
use super::physical_memory_bytes;
use super::{MuPdfBackend, page_number};

#[cfg(windows)]
pub(in crate::pdf) struct PrintRaster {
    pub(in crate::pdf) spec: TileSpec,
    pub(in crate::pdf) page_pixel_width: u32,
    pub(in crate::pdf) page_pixel_height: u32,
    pub(in crate::pdf) pixels_rgba: Vec<u8>,
}

impl MuPdfBackend {
    // =================================================================
    // サムネイルとタイルの描画
    // =================================================================
    /// 同じ注釈付きタイル経路を使って、上限付きのページ全体画像を描画する。
    pub(in crate::pdf) fn render_thumbnail(
        &mut self,
        request: ThumbnailRequest,
    ) -> Result<Option<RenderedThumbnail>> {
        ensure!(
            request.max_pixel_width > 0 && request.max_pixel_height > 0,
            "thumbnail dimensions must be positive"
        );
        ensure!(
            request.max_pixel_width <= TILE_EDGE_PIXELS
                && request.max_pixel_height <= TILE_EDGE_PIXELS,
            "thumbnail dimensions exceed the single-tile transfer bound"
        );
        page_number(request.page_index, self.page_bounds.len())?;
        if request.expected_revision != self.revision {
            return Ok(None);
        }

        let bounds = self.page_bounds[request.page_index];
        let scale = (request.max_pixel_width as f32 / bounds.width())
            .min(request.max_pixel_height as f32 / bounds.height());
        ensure!(
            scale.is_finite() && scale > 0.0,
            "thumbnail scale must be finite and positive"
        );
        let pixel_bounds = Rect::new(bounds.x0, bounds.y0, bounds.x1, bounds.y1)
            .transform(&Matrix::new_scale(scale, scale))
            .round();
        let pixel_width = u32::try_from(pixel_bounds.x1 - pixel_bounds.x0)?;
        let pixel_height = u32::try_from(pixel_bounds.y1 - pixel_bounds.y0)?;
        let tile = self.render_tile(TileRequest {
            page_index: request.page_index,
            zoom: scale,
            pixels_per_point: 1.0,
            scale,
            generation: request.generation,
            expected_revision: request.expected_revision,
            spec: TileSpec {
                pixel_x: 0,
                pixel_y: 0,
                pixel_width,
                pixel_height,
            },
            priority: crate::domain::document::RenderPriority::PreviousViewport,
        })?;
        Ok(tile.map(|tile| RenderedThumbnail {
            page_index: tile.page_index,
            max_pixel_width: request.max_pixel_width,
            max_pixel_height: request.max_pixel_height,
            generation: tile.generation,
            revision: tile.revision,
            pixel_width: tile.spec.pixel_width,
            pixel_height: tile.spec.pixel_height,
            pixels_rgba: tile.pixels_rgba,
        }))
    }

    pub(in crate::pdf) fn render_tile(
        &mut self,
        request: TileRequest,
    ) -> Result<Option<RenderedTile>> {
        // 有限でない、または正でない行列は MuPDF で意味のない寸法を生むため、
        // 無効なズーム状態はアダプター境界で拒否する。
        ensure!(
            request.scale.is_finite() && request.scale > 0.0,
            "render scale must be finite and positive"
        );
        ensure!(
            request.spec.pixel_width > 0 && request.spec.pixel_height > 0,
            "tile dimensions must be positive"
        );
        page_number(request.page_index, self.page_bounds.len())?;
        // 変更がキュー済みの先読み処理を追い越すことがある。古いタイルは通常のキャンセルであり、
        // ユーザーに表示すべきドキュメントエラーではない。
        if request.expected_revision != self.revision {
            return Ok(None);
        }

        let bounds = self.page_bounds[request.page_index];
        // レンダー診断値はリリースのタイル転送契約に含めないため計測しない。
        #[cfg(debug_assertions)]
        let render_started = Instant::now();
        let transform = Matrix::new_scale(request.scale, request.scale);
        let page_pixel_bounds = Rect::new(bounds.x0, bounds.y0, bounds.x1, bounds.y1)
            .transform(&transform)
            .round();
        let page_pixel_width = u32::try_from(page_pixel_bounds.x1 - page_pixel_bounds.x0)
            .context("MuPDF returned a negative page pixel width")?;
        let page_pixel_height = u32::try_from(page_pixel_bounds.y1 - page_pixel_bounds.y0)
            .context("MuPDF returned a negative page pixel height")?;
        let clip = tile_clip(page_pixel_bounds, request.spec)?;
        let mut pixmap = Pixmap::new_with_rect(&Colorspace::device_rgb(), clip, false)?;
        // MuPDF は新しく割り当てた Pixmap を初期化しない。塗りつぶされた内容の外側で
        // 想定される PDF ページ背景は不透明な白である。
        pixmap.clear_with(255)?;
        let device = Device::from_pixmap_with_clip(&pixmap, clip)?;
        let display_list = self.display_list(request.page_index)?;
        display_list.run(&device, &transform, Rect::from(clip))?;
        drop(device);

        let pixel_width = usize::try_from(pixmap.width())?;
        let pixel_height = usize::try_from(pixmap.height())?;
        let component_count = usize::from(pixmap.n());
        let stride =
            usize::try_from(pixmap.stride()).context("MuPDF returned a negative pixmap stride")?;
        let pixels_rgba = pixmap_samples_to_rgba(
            pixmap.samples(),
            pixel_width,
            pixel_height,
            stride,
            component_count,
        )?;

        let pixel_x = u32::try_from(pixmap.x() - page_pixel_bounds.x0)
            .context("MuPDF returned a tile origin before the page")?;
        let pixel_y = u32::try_from(pixmap.y() - page_pixel_bounds.y0)
            .context("MuPDF returned a tile origin before the page")?;
        Ok(Some(RenderedTile {
            page_index: request.page_index,
            zoom: request.zoom,
            pixels_per_point: request.pixels_per_point,
            #[cfg(debug_assertions)]
            scale: request.scale,
            generation: request.generation,
            revision: self.revision,
            spec: TileSpec {
                pixel_x,
                pixel_y,
                pixel_width: pixmap.width(),
                pixel_height: pixmap.height(),
            },
            page_pixel_width,
            page_pixel_height,
            pixels_rgba,
            bounds,
            #[cfg(debug_assertions)]
            render_time: render_started.elapsed(),
            #[cfg(debug_assertions)]
            physical_memory_bytes: physical_memory_bytes(),
        }))
    }

    // =================================================================
    // 印刷ストリップの描画
    // =================================================================
    /// 印刷専用に、ページの表示座標へ追加回転を適用した帯を描画する。
    ///
    /// 回転後のページ全体を一度に保持せず、通常のMuPDF display listと同じstale検査を
    /// 通すことで、印刷専用のラスタ経路でも既存の8 MiB strip契約を維持する。
    #[cfg(windows)]
    pub(in crate::pdf) fn render_print_strip(
        &mut self,
        page_index: usize,
        scale: f32,
        rotation: PdfRotation,
        spec: TileSpec,
        expected_revision: u64,
    ) -> Result<Option<PrintRaster>> {
        ensure!(
            scale.is_finite() && scale > 0.0,
            "print scale must be finite and positive"
        );
        ensure!(
            spec.pixel_width > 0 && spec.pixel_height > 0,
            "print strip dimensions must be positive"
        );
        page_number(page_index, self.page_bounds.len())?;
        if expected_revision != self.revision {
            return Ok(None);
        }

        let bounds = self.page_bounds[page_index];
        let (transform, page_pixel_bounds) = Self::print_transform(bounds, scale, rotation)?;
        let clip = tile_clip(page_pixel_bounds, spec)?;
        let mut pixmap = Pixmap::new_with_rect(&Colorspace::device_rgb(), clip, false)?;
        pixmap.clear_with(255)?;
        let device = Device::from_pixmap_with_clip(&pixmap, clip)?;
        let display_list = self.display_list(page_index)?;
        display_list.run(&device, &transform, Rect::from(clip))?;
        drop(device);

        let pixel_width = usize::try_from(pixmap.width())?;
        let pixel_height = usize::try_from(pixmap.height())?;
        let component_count = usize::from(pixmap.n());
        let stride =
            usize::try_from(pixmap.stride()).context("MuPDF returned a negative pixmap stride")?;
        let pixels_rgba = pixmap_samples_to_rgba(
            pixmap.samples(),
            pixel_width,
            pixel_height,
            stride,
            component_count,
        )?;
        let pixel_x = u32::try_from(pixmap.x() - page_pixel_bounds.x0)
            .context("MuPDF returned a print strip origin before the page")?;
        let pixel_y = u32::try_from(pixmap.y() - page_pixel_bounds.y0)
            .context("MuPDF returned a print strip origin before the page")?;
        Ok(Some(PrintRaster {
            spec: TileSpec {
                pixel_x,
                pixel_y,
                pixel_width: pixmap.width(),
                pixel_height: pixmap.height(),
            },
            page_pixel_width: u32::try_from(page_pixel_bounds.x1 - page_pixel_bounds.x0)?,
            page_pixel_height: u32::try_from(page_pixel_bounds.y1 - page_pixel_bounds.y0)?,
            pixels_rgba,
        }))
    }

    #[cfg(any(windows, test))]
    pub(in crate::pdf) fn print_transform(
        bounds: PageRect,
        scale: f32,
        rotation: PdfRotation,
    ) -> Result<(Matrix, IRect)> {
        ensure!(
            bounds.width().is_finite()
                && bounds.height().is_finite()
                && bounds.width() > 0.0
                && bounds.height() > 0.0,
            "print page bounds must be finite and positive"
        );
        let transform = match rotation {
            PdfRotation::None => Matrix::new_scale(scale, scale),
            // MuPDFの表示座標は左上原点・Y下向きなので、正角度を時計回りとして扱う。
            // 平行移動は回転後の最小座標を0へ戻し、PrintLayoutの帯座標と一致させる。
            PdfRotation::Clockwise90 => Matrix::new(
                0.0,
                scale,
                -scale,
                0.0,
                bounds.y1 * scale,
                -bounds.x0 * scale,
            ),
            PdfRotation::Clockwise270 => Matrix::new(
                0.0,
                -scale,
                scale,
                0.0,
                -bounds.y0 * scale,
                bounds.x1 * scale,
            ),
        };
        let page_pixel_bounds = Rect::new(bounds.x0, bounds.y0, bounds.x1, bounds.y1)
            .transform(&transform)
            .round();
        ensure!(
            page_pixel_bounds.x0 <= page_pixel_bounds.x1
                && page_pixel_bounds.y0 <= page_pixel_bounds.y1
                && !page_pixel_bounds.is_empty(),
            "MuPDF returned an empty rotated print page"
        );
        Ok((transform, page_pixel_bounds))
    }
}

// =================================================================
// 印刷・タイルの座標と画素の変換
// =================================================================
/// ページローカルのタイル要求を MuPDF のデバイス座標へ変換する。
///
/// 最終的な交差判定では Rust のレイアウト計算と MuPDF の矩形丸めによる 1 ピクセルの端差を
/// 許容するが、ページと全く重ならないタイルは拒否する。
fn tile_clip(page_bounds: IRect, spec: TileSpec) -> Result<IRect> {
    let local_x0 = i32::try_from(spec.pixel_x).context("tile x exceeds MuPDF's range")?;
    let local_y0 = i32::try_from(spec.pixel_y).context("tile y exceeds MuPDF's range")?;
    let width = i32::try_from(spec.pixel_width).context("tile width exceeds MuPDF's range")?;
    let height = i32::try_from(spec.pixel_height).context("tile height exceeds MuPDF's range")?;
    let local_x1 = local_x0
        .checked_add(width)
        .context("tile right edge overflowed")?;
    let local_y1 = local_y0
        .checked_add(height)
        .context("tile bottom edge overflowed")?;
    let requested = IRect::new(
        page_bounds
            .x0
            .checked_add(local_x0)
            .context("tile device x overflowed")?,
        page_bounds
            .y0
            .checked_add(local_y0)
            .context("tile device y overflowed")?,
        page_bounds
            .x0
            .checked_add(local_x1)
            .context("tile device right edge overflowed")?,
        page_bounds
            .y0
            .checked_add(local_y1)
            .context("tile device bottom edge overflowed")?,
    );
    let clip = requested.intersect(&page_bounds);
    ensure!(!clip.is_empty(), "tile does not intersect the PDF page");
    Ok(clip)
}

fn pixmap_samples_to_rgba(
    samples: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    component_count: usize,
) -> Result<Vec<u8>> {
    ensure!(
        component_count == 3 || component_count == 4,
        "expected an RGB or RGBA MuPDF pixmap, got {component_count} components"
    );
    let row_bytes = width
        .checked_mul(component_count)
        .context("pixmap row byte count overflowed")?;
    ensure!(
        stride >= row_bytes,
        "MuPDF pixmap stride is shorter than one row"
    );
    let required_bytes = stride
        .checked_mul(height)
        .context("pixmap byte count overflowed")?;
    ensure!(
        samples.len() >= required_bytes,
        "MuPDF pixmap sample buffer is shorter than its dimensions"
    );

    let output_capacity = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("RGBA output byte count overflowed")?;
    let mut rgba = Vec::with_capacity(output_capacity);
    for row in samples.chunks(stride).take(height) {
        let row = &row[..row_bytes];
        if component_count == 4 {
            rgba.extend_from_slice(row);
        } else {
            for &[red, green, blue] in row.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[red, green, blue, 255]);
            }
        }
    }
    Ok(rgba)
}

#[cfg(test)]
#[path = "tests/raster.rs"]
mod tests;
