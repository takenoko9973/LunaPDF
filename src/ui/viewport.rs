mod interaction;
mod paint;
#[cfg(test)]
mod tests;

use eframe::egui::{Rect, Vec2};

use crate::domain::annotation::AnnotationPageSnapshot;
use crate::domain::document::PageRect;
use crate::domain::selection::{PageLinkTarget, PagePoint, SelectionSnapshot, TextPageSnapshot};
use crate::ui::annotation_editor::{AnnotationContextTarget, AnnotationUiAction};

use interaction::PrimaryInteraction;
pub(crate) use interaction::pdf_cursor_icon;
pub(crate) use paint::{screen_rect_for_tile, tile_rect_for_page};

#[derive(Default)]
pub(crate) struct PageViewport {
    primary_interaction: PrimaryInteraction,
    context_page: Option<usize>,
    context_target: Option<AnnotationContextTarget>,
}

#[derive(Default)]
pub(crate) struct PageInteraction {
    pub(crate) completed_drag: Option<(usize, PagePoint, PagePoint)>,
    pub(crate) clicked_link: Option<PageLinkTarget>,
    pub(crate) annotation_action: Option<AnnotationUiAction>,
    pub(crate) pan_delta: Option<Vec2>,
    pub(crate) clear_selection: bool,
    pub(crate) cursor_target: Option<PageCursorTarget>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageCursorTarget {
    Text,
    Link,
    Annotation,
    OtherInteractive,
    Blank,
    Background,
}
pub(crate) struct PageInteractionInput<'a> {
    pub(crate) screen_rect: Rect,
    pub(crate) page_index: usize,
    pub(crate) bounds: PageRect,
    pub(crate) text_snapshot: Option<&'a TextPageSnapshot>,
    pub(crate) selection: Option<&'a SelectionSnapshot>,
    pub(crate) annotation_page: Option<&'a AnnotationPageSnapshot>,
    pub(crate) can_create_highlight: bool,
    pub(crate) suppress_annotation_hover: bool,
    pub(crate) input_excluded_rect: Option<Rect>,
}
