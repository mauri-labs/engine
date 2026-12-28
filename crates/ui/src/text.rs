//! Single-line text for bounded HUD labels and table cells.
use egui::{Align2, Color32, FontId, Rect};

/// Lay out one line, truncating at a glyph boundary with an ellipsis.
pub fn layout_ellipsized(
    painter: &egui::Painter,
    text: &str,
    max_width: f32,
    font_id: FontId,
    color: Color32,
    italics: bool,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id,
            color,
            italics,
            ..Default::default()
        },
    );
    job.wrap.max_width = max_width.max(0.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    painter.layout_job(job)
}

/// Align text inside a cell and respect both the cell and the caller's clip rectangle.
pub fn paint_ellipsized(
    painter: &egui::Painter,
    rect: Rect,
    align: Align2,
    text: &str,
    font_id: FontId,
    color: Color32,
    italics: bool,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 || text.is_empty() {
        return;
    }
    let clip = painter.clip_rect().intersect(rect);
    if !clip.is_positive() {
        return;
    }
    let galley = layout_ellipsized(painter, text, rect.width(), font_id, color, italics);
    let pos = align.align_size_within_rect(galley.size(), rect).min;
    painter.with_clip_rect(clip).galley(pos, galley, color);
}
