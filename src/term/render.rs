//! GPUI painting of a terminal session: cell grid, text runs, cursor,
//! selection, iTerm2/Sixel/Kitty graphics, prompt marks and scrollbar.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, BorderStyle, Bounds, Corners, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight,
    Hsla, Pixels, Point, RenderImage, SharedString, StrikethroughStyle, TextAlign, TextRun,
    UnderlineStyle, Window, fill, outline, point, px, quad, rgb, size,
};
use rio_vt::ansi::CursorShape;
use rio_vt::ansi::graphics::{
    KittyOverlayGeometry, OverlayViewport, atlas_overlay_geometry, kitty_overlay_geometry,
};
use rio_vt::config::colors::term::TermColors;
use rio_vt::config::colors::{AnsiColor, ColorRgb, NamedColor};
use rio_vt::crosswords::grid::row::Row;
use rio_vt::crosswords::pos::{Column, Line, Pos};
use rio_vt::crosswords::square::{Square, Wide};
use rio_vt::crosswords::style::{Style, StyleFlags};
use rio_vt::event::TerminalDamage;

use super::{CellMetrics, MarkKind, SearchMatch, TerminalSession};
use crate::theme::{Rgb, Theme};

fn hsla(c: Rgb) -> Hsla {
    rgb(c.to_hex()).into()
}

/// Resolved terminal palette (theme + runtime OSC color overrides).
struct Palette {
    fg: Rgb,
    bg: Rgb,
    cursor: Rgb,
    cursor_text: Rgb,
    bold: Rgb,
    ansi: [Rgb; 16],
    selection: Hsla,
    selected_text: Option<Rgb>,
    cursor_line: Hsla,
}

impl Palette {
    fn new(theme: &Theme, overrides: &TermColors, custom: &HashMap<String, Rgb>) -> Self {
        let mut palette = Self {
            fg: theme.foreground,
            bg: theme.background,
            cursor: theme.cursor,
            cursor_text: theme.cursor_text,
            bold: theme.bold,
            ansi: theme.ansi,
            selection: Hsla { a: 0.45, ..hsla(theme.selection) },
            selected_text: Some(theme.selected_text),
            cursor_line: Hsla { a: 0.08, ..hsla(theme.foreground) },
        };
        // Runtime OSC 1337;SetColors overrides.
        for (key, color) in custom {
            let color = *color;
            match key.as_str() {
                "fg" => palette.fg = color,
                "bg" => palette.bg = color,
                "bold" => palette.bold = color,
                "curbg" | "cursor" => palette.cursor = color,
                "curfg" | "cursor_text" => palette.cursor_text = color,
                "selbg" | "selection" => {
                    palette.selection = Hsla { a: 0.45, ..hsla(color) };
                }
                "selfg" | "selected_text" => palette.selected_text = Some(color),
                "black" => palette.ansi[0] = color,
                "red" => palette.ansi[1] = color,
                "green" => palette.ansi[2] = color,
                "yellow" => palette.ansi[3] = color,
                "blue" => palette.ansi[4] = color,
                "magenta" => palette.ansi[5] = color,
                "cyan" => palette.ansi[6] = color,
                "white" => palette.ansi[7] = color,
                "br_black" => palette.ansi[8] = color,
                "br_red" => palette.ansi[9] = color,
                "br_green" => palette.ansi[10] = color,
                "br_yellow" => palette.ansi[11] = color,
                "br_blue" => palette.ansi[12] = color,
                "br_magenta" => palette.ansi[13] = color,
                "br_cyan" => palette.ansi[14] = color,
                "br_white" => palette.ansi[15] = color,
                _ => {}
            }
        }
        let get = |index: usize| {
            overrides[index].map(|arr| {
                let c = ColorRgb::from_color_arr(arr);
                Rgb::new(c.r, c.g, c.b)
            })
        };
        for i in 0..16 {
            if let Some(c) = get(i) {
                palette.ansi[i] = c;
            }
        }
        if let Some(c) = get(NamedColor::Foreground as usize) {
            palette.fg = c;
        }
        if let Some(c) = get(NamedColor::Background as usize) {
            palette.bg = c;
        }
        if let Some(c) = get(NamedColor::Cursor as usize) {
            palette.cursor = c;
        }
        palette
    }

    fn named(&self, n: NamedColor) -> Rgb {
        let idx = n as usize;
        match idx {
            0..=15 => self.ansi[idx],
            256 | 267 => self.fg,
            257 => self.bg,
            258 => self.cursor,
            259..=266 => self.ansi[idx - 259].dim(),
            268 => self.fg.dim(),
            _ => self.fg,
        }
    }

    fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.ansi[index as usize],
            16..=231 => {
                const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
                let i = index as usize - 16;
                Rgb::new(LEVELS[i / 36], LEVELS[(i / 6) % 6], LEVELS[i % 6])
            }
            232..=255 => {
                let v = 8 + (index as u16 - 232) * 10;
                Rgb::new(v as u8, v as u8, v as u8)
            }
        }
    }

    fn resolve(&self, color: AnsiColor) -> Rgb {
        match color {
            AnsiColor::Named(n) => self.named(n),
            AnsiColor::Spec(c) => Rgb::new(c.r, c.g, c.b),
            AnsiColor::Indexed(i) => self.indexed(i),
        }
    }

    fn foreground(&self, color: AnsiColor, dim: bool, bold: bool) -> Hsla {
        let mut c = self.resolve(color);
        if bold && matches!(color, AnsiColor::Named(NamedColor::Foreground)) {
            c = self.bold;
        }
        if dim {
            c = c.dim();
        }
        hsla(c)
    }

    fn background(&self, color: AnsiColor) -> Option<Hsla> {
        match color {
            AnsiColor::Named(NamedColor::Background) => None,
            other => Some(hsla(self.resolve(other))),
        }
    }
}

#[derive(Clone, PartialEq)]
struct RunStyle {
    bold: bool,
    italic: bool,
    color: Hsla,
    underline: Option<bool>, // Some(wavy)
    strikethrough: bool,
}

impl RunStyle {
    fn font(&self, family: &SharedString, fallbacks: &FontFallbacks) -> Font {
        Font {
            family: family.clone(),
            weight: if self.bold { FontWeight::BOLD } else { FontWeight::NORMAL },
            style: if self.italic { FontStyle::Italic } else { FontStyle::Normal },
            features: FontFeatures::default(),
            fallbacks: Some(fallbacks.clone()),
        }
    }

    fn make_run(&self, len: usize, family: &SharedString, fallbacks: &FontFallbacks) -> TextRun {
        TextRun {
            len,
            font: self.font(family, fallbacks),
            color: self.color,
            background_color: None,
            underline: self.underline.map(|wavy| UnderlineStyle {
                thickness: px(1.0),
                color: Some(self.color),
                wavy,
            }),
            strikethrough: self.strikethrough.then(|| StrikethroughStyle {
                thickness: px(1.0),
                color: Some(self.color),
            }),
        }
    }
}

struct Batch {
    row: usize,
    col: usize,
    next_col: usize,
    ascii: bool,
    text: String,
    runs: Vec<TextRun>,
    last_style: Option<RunStyle>,
}

impl Batch {
    fn new(row: usize, col: usize, ascii: bool) -> Self {
        Self {
            row,
            col,
            next_col: col,
            ascii,
            text: String::new(),
            runs: Vec::new(),
            last_style: None,
        }
    }

    fn push(
        &mut self,
        text: &str,
        width: usize,
        style: RunStyle,
        family: &SharedString,
        fallbacks: &FontFallbacks,
    ) {
        self.text.push_str(text);
        let bytes = text.len();
        let same = self.last_style.as_ref() == Some(&style);
        if same {
            if let Some(last) = self.runs.last_mut() {
                last.len += bytes;
            }
        } else {
            self.runs.push(style.make_run(bytes, family, fallbacks));
            self.last_style = Some(style);
        }
        self.next_col += width;
    }
}

struct CursorPaint {
    bounds: Bounds<Pixels>,
    shape: CursorShape,
    focused: bool,
}

/// Paint the whole terminal into `bounds`.
/// Search matches to highlight in the visible viewport.
pub struct SearchOverlay<'a> {
    pub matches: &'a [SearchMatch],
    pub current: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
pub fn paint_terminal(
    session: &mut TerminalSession,
    outer_bounds: Bounds<Pixels>,
    bounds: Bounds<Pixels>,
    metrics: CellMetrics,
    font_family: &SharedString,
    fallbacks: &FontFallbacks,
    preedit: Option<&str>,
    search: Option<SearchOverlay<'_>>,
    hovered_annotation: Option<usize>,
    hovered_link: Option<&[(usize, usize, usize)]>,
    background_alpha: f32,
    inactive_dim: f32,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = session.theme.clone();
    let background = Hsla {
        a: background_alpha.clamp(0.0, 1.0),
        ..hsla(theme.background)
    };
    // Fill the full outer pane bounds (including the inner padding margin) so
    // the edges of the terminal never show a transparent gap.
    window.paint_quad(fill(outer_bounds, background));

    if let Some(error) = session.error.clone() {
        paint_message(&error, bounds, metrics, hsla(theme.ansi[1]), window, cx);
        return;
    }

    let palette = Palette::new(&theme, session.term.colors(), &session.color_overrides);

    let mut rows: Vec<Row<Square>> = Vec::new();
    let mut row_styles: Vec<Vec<Style>> = Vec::new();
    let mut extras = Default::default();
    session
        .term
        .snapshot_visible(&TerminalDamage::Full, &mut rows, &mut row_styles, &mut extras);

    let offset = session.term.display_offset() as i32;
    let base_abs = session.term.lines_evicted() as i64 + session.term.history_size() as i64;
    let visible_top = base_abs - offset as i64;
    let cursor = session.term.cursor();
    let cursor_shape = session.cursor_shape_override.unwrap_or(cursor.content);
    let cursor_point = cursor.pos;
    let preedit_active = preedit.is_some_and(|text| !text.is_empty());
    // Blinking cursor: stay solid while unfocused (hollow), right after
    // input/output, or when blinking is disabled.
    let blink_show = !session.cursor_blink
        || !focused
        || session.blink_on
        || session.last_activity.elapsed() < std::time::Duration::from_millis(500);
    let cursor_visible =
        cursor_shape != CursorShape::Hidden && !preedit_active && blink_show;
    let selection_range = session
        .term
        .selection
        .as_ref()
        .and_then(|s| s.to_range(&session.term));

    let cell_w = f32::from(metrics.width);
    let cell_h = f32::from(metrics.height);
    let origin = bounds.origin;
    let cell_origin = |row: usize, col: usize| {
        origin + point(px(col as f32 * cell_w), px(row as f32 * cell_h))
    };

    let mut backgrounds: Vec<(Bounds<Pixels>, Hsla)> = Vec::new();
    let mut batches: Vec<Batch> = Vec::new();
    let mut cursor_paint: Option<CursorPaint> = None;
    let mut block_cursor: Option<(Bounds<Pixels>, Hsla)> = None;
    let mut current: Option<Batch> = None;
    let highlight_cursor_line = session.highlight_cursor_line;

    // Precompute search highlight column ranges per visible row.
    // `overlay.matches` is sorted in ascending grid order, so binary search
    // jumps straight to the first match that can overlap the visible viewport.
    let mut search_rows: Vec<Vec<(usize, usize, bool)>> = vec![Vec::new(); rows.len()];
    let search_bg = Hsla { a: 0.35, ..hsla(theme.ansi[3]) };
    let search_current_bg = Hsla { a: 0.75, ..hsla(theme.ansi[3]) };
    if let Some(overlay) = &search {
        let visible_bottom = visible_top + rows.len() as i64;
        let start_idx = overlay
            .matches
            .partition_point(|m| m.abs_end < visible_top);
        for (rel_idx, m) in overlay.matches[start_idx..].iter().enumerate() {
            if m.abs_start >= visible_bottom {
                break;
            }
            let idx = start_idx + rel_idx;
            let is_current = overlay.current == Some(idx);
            let first = m.abs_start.max(visible_top);
            let last = m.abs_end.min(visible_bottom - 1);
            for abs in first..=last {
                let row = (abs - visible_top) as usize;
                let start_col = if abs == m.abs_start { m.start_col } else { 0 };
                let end_col = if abs == m.abs_end {
                    m.end_col
                } else {
                    session.cols.saturating_sub(1)
                };
                if start_col <= end_col {
                    search_rows[row].push((start_col, end_col, is_current));
                }
            }
        }
    }

    for (row_idx, row) in rows.iter().enumerate() {
        let mut bg_run: Option<(usize, usize, Hsla)> = None;
        let flush_bg = |run: &mut Option<(usize, usize, Hsla)>,
                        backgrounds: &mut Vec<(Bounds<Pixels>, Hsla)>| {
            if let Some((start, end, color)) = run.take() {
                let rect = Bounds::new(
                    cell_origin(row_idx, start),
                    size(px((end - start) as f32 * cell_w), px(cell_h)),
                );
                backgrounds.push((rect, color));
            }
        };

        for (col, square) in row.inner.iter().enumerate() {
            if col >= session.cols {
                break;
            }
            let width = match square.wide() {
                Wide::Spacer | Wide::LeadingSpacer => continue,
                Wide::Wide => 2,
                Wide::Narrow => 1,
            };
            let style = row_styles
                .get(row_idx)
                .and_then(|styles| styles.get(col))
                .copied()
                .unwrap_or_default();
            let flags = style.flags;
            let cell_pos = Pos::new(Line(row_idx as i32 - offset), Column(col));

            let mut fg = palette.foreground(
                style.fg,
                flags.contains(StyleFlags::DIM),
                flags.contains(StyleFlags::BOLD),
            );
            let mut bg = palette.background(style.bg);
            if flags.contains(StyleFlags::INVERSE) {
                let new_bg = fg;
                fg = bg.unwrap_or_else(|| hsla(palette.bg));
                bg = Some(new_bg);
            }
            let selected = selection_range.is_some_and(|s| s.contains(cell_pos));
            if selected {
                bg = Some(palette.selection);
                if let Some(st) = palette.selected_text {
                    fg = hsla(st);
                }
            }
            if let Some((_, _, is_current)) = search_rows[row_idx]
                .iter()
                .find(|(start, end, _)| col >= *start && col <= *end)
            {
                bg = Some(if *is_current { search_current_bg } else { search_bg });
            }
            if highlight_cursor_line
                && cursor_point.row.0 == row_idx as i32 - offset
                && !selected
            {
                bg = Some(palette.cursor_line);
            }

            let is_cursor = cursor_visible && cell_pos == cursor_point;
            if is_cursor {
                let rect = Bounds::new(
                    cell_origin(row_idx, col),
                    size(px(cell_w * width as f32), px(cell_h)),
                );
                cursor_paint = Some(CursorPaint {
                    bounds: rect,
                    shape: cursor_shape,
                    focused,
                });
                if focused && cursor_shape == CursorShape::Block {
                    block_cursor = Some((rect, hsla(palette.cursor)));
                    fg = hsla(palette.cursor_text);
                }
            }
            if flags.contains(StyleFlags::HIDDEN) {
                fg.a = 0.0;
            }

            // Merge background runs.
            match (&mut bg_run, bg) {
                (Some((_, end, color)), Some(c)) if *end == col && *color == c => {
                    *end = col + width;
                }
                (_, Some(c)) => {
                    flush_bg(&mut bg_run, &mut backgrounds);
                    bg_run = Some((col, col + width, c));
                }
                (_, None) => flush_bg(&mut bg_run, &mut backgrounds),
            }

            // Glyph text.
            let decorated = flags.intersects(StyleFlags::ALL_UNDERLINES | StyleFlags::STRIKEOUT);
            let mut c = square.c();
            if c == '\0' {
                c = ' ';
            }
            let placeholder = c == '\u{10EEEE}';
            let zero_width: Vec<char> = square
                .extras_id_checked()
                .and_then(|id| extras.get(&id))
                .map(|e| e.zerowidth.clone())
                .unwrap_or_default();
            let text: String = if placeholder || flags.contains(StyleFlags::HIDDEN) {
                " ".to_string()
            } else if zero_width.is_empty() {
                c.to_string()
            } else {
                std::iter::once(c).chain(zero_width).collect()
            };
            let ascii = width == 1 && text.len() == 1 && text.is_ascii();
            let run_style = RunStyle {
                bold: flags.contains(StyleFlags::BOLD),
                italic: flags.contains(StyleFlags::ITALIC),
                color: fg,
                underline: flags
                    .underline_kind()
                    .map(|kind| kind == rio_vt::crosswords::style::UnderlineKind::Curly),
                strikethrough: flags.contains(StyleFlags::STRIKEOUT),
            };

            let _ = decorated;
            let joins = ascii
                && current.as_ref().is_some_and(|b| {
                    b.row == row_idx
                        && b.next_col == col
                        && b.ascii
                        && b.last_style.as_ref() == Some(&run_style)
                });
            if joins {
                if let Some(batch) = current.as_mut() {
                    batch.push(&text, width, run_style, font_family, fallbacks);
                }
                continue;
            }
            if let Some(done) = current.take() {
                batches.push(done);
            }
            if ascii {
                let mut batch = Batch::new(row_idx, col, true);
                batch.push(&text, width, run_style, font_family, fallbacks);
                current = Some(batch);
            } else {
                // Non-ASCII / wide glyphs get their own origin so they
                // never push the rest of the row off the grid.
                let mut batch = Batch::new(row_idx, col, false);
                batch.push(&text, width, run_style, font_family, fallbacks);
                batches.push(batch);
            }
        }
        flush_bg(&mut bg_run, &mut backgrounds);
    }
    if let Some(done) = current.take() {
        batches.push(done);
    }

    let visible_rows = rows.len();

    window.paint_layer(|window| {
        for (rect, color) in &backgrounds {
            window.paint_quad(fill(*rect, *color));
        }
        if let Some((rect, color)) = block_cursor {
            window.paint_quad(fill(rect, color));
        }

        paint_images(session, visible_rows, metrics, bounds, window);

        let text_system = window.text_system().clone();
        for batch in &batches {
            let shaped = text_system.shape_line(
                batch.text.clone().into(),
                metrics.font_size,
                &batch.runs,
                None,
            );
            let pos = origin
                + point(px(batch.col as f32 * cell_w), px(batch.row as f32 * cell_h));
            let _ = shaped.paint(pos, metrics.height, TextAlign::Left, None, window, cx);
        }

        // Prompt / user marks.
        let visible_bottom = visible_top + visible_rows as i64;
        for mark in &session.marks {
            if mark.abs_line < visible_top || mark.abs_line >= visible_bottom {
                continue;
            }
            let row = (mark.abs_line - visible_top) as usize;
            let color = hsla(match mark.kind {
                MarkKind::Prompt => theme.mark_prompt,
                MarkKind::Command => theme.mark_command,
                MarkKind::User => theme.cursor,
            });
            let top = origin.y + px(row as f32 * cell_h);
            window.paint_quad(fill(
                Bounds::new(point(bounds.origin.x, top), size(px(2.0), px(cell_h))),
                color,
            ));
            let tick_y = top + px((cell_h * 0.5 - 1.0).max(0.0));
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.right() - px(6.0), tick_y),
                    size(px(6.0), px(2.0)),
                ),
                color,
            ));
        }

        // Scrollbar.
        let history = session.term.history_size();
        if history > 0 && visible_rows > 0 {
            let track_x = bounds.right() - px(8.0);
            let track_h = f32::from(bounds.size.height);
            let track_color = Hsla { a: 0.06, ..hsla(theme.foreground) };
            window.paint_quad(fill(
                Bounds::new(point(track_x, bounds.origin.y), size(px(6.0), bounds.size.height)),
                track_color,
            ));
            let visible = visible_rows as f32;
            let total = visible + history as f32;
            let thumb_h = (track_h * visible / total).clamp(track_h.min(24.0), track_h);
            let frac = (history as f32 - offset as f32) / history as f32;
            let thumb_y = f32::from(bounds.origin.y) + (track_h - thumb_h) * frac;
            let thumb_color = Hsla { a: 0.35, ..hsla(theme.foreground) };
            window.paint_quad(fill(
                Bounds::new(point(track_x + px(1.0), px(thumb_y)), size(px(4.0), px(thumb_h))),
                thumb_color,
            ));
        }
    });

    // Inline IME preedit (composing text) at the cursor with an underline
    // and a caret, like Terminal.app / iTerm2.
    if let Some(text) = preedit.filter(|t| !t.is_empty()) {
        let row = cursor_point.row.0 + offset;
        let col = cursor_point.col.0;
        if row >= 0 && (row as usize) < visible_rows && col < session.cols {
            let max_chars = session.cols.saturating_sub(col).max(1);
            let visible_text: String = text.chars().take(max_chars).collect();
            let style = RunStyle {
                bold: false,
                italic: false,
                color: hsla(palette.fg),
                underline: Some(false),
                strikethrough: false,
            };
            let run = style.make_run(visible_text.len(), font_family, fallbacks);
            let shaped = window.text_system().shape_line(
                visible_text.into(),
                metrics.font_size,
                &[run],
                None,
            );
            let pos = cell_origin(row as usize, col);
            let _ = shaped.paint(pos, metrics.height, TextAlign::Left, None, window, cx);
            let caret_x = pos.x + shaped.width();
            window.paint_quad(fill(
                Bounds::new(point(caret_x, pos.y), size(px(2.0), px(cell_h))),
                hsla(palette.cursor),
            ));
        }
    }

    // Beam / underline / unfocused outline cursor, above the text.
    if let Some(cursor) = cursor_paint {
        let color = hsla(palette.cursor);
        let b = cursor.bounds;
        match (cursor.focused, cursor.shape) {
            (_, CursorShape::Hidden) | (true, CursorShape::Block) => {}
            (true, CursorShape::Beam) => {
                window.paint_quad(fill(
                    Bounds::new(b.origin, size(px(2.0), b.size.height)),
                    color,
                ));
            }
            (true, CursorShape::Underline) => {
                let y = b.origin.y + b.size.height - px(2.0);
                window.paint_quad(fill(
                    Bounds::new(point(b.origin.x, y), size(b.size.width, px(2.0))),
                    color,
                ));
            }
            _ => {
                window.paint_quad(outline(b, color, BorderStyle::default()));
            }
        }
    }

    // iTerm2 annotations: markers in the right gutter and a popup for the
    // open (AddAnnotation) or hovered one.
    let visible_bottom = visible_top + visible_rows as i64;
    let mut active_annotation: Option<usize> = None;
    for (idx, ann) in session.annotations.iter().enumerate() {
        if ann.abs_line < visible_top || ann.abs_line >= visible_bottom {
            continue;
        }
        let row = (ann.abs_line - visible_top) as usize;
        let mut color = hsla(theme.mark_command);
        if ann.hidden {
            color.a = 0.6;
        }
        let marker_rect = Bounds::new(
            point(bounds.right() - px(16.0), origin.y + px(row as f32 * cell_h + 2.0)),
            size(px(6.0), px((cell_h - 4.0).max(4.0))),
        );
        window.paint_quad(fill(marker_rect, color));
        // Underline the annotated cell range.
        let start_col = ann.col.min(session.cols.saturating_sub(1));
        let end_col = (ann.col + ann.length).min(session.cols).max(start_col + 1);
        let underline = Bounds::new(
            point(
                origin.x + px(start_col as f32 * cell_w),
                origin.y + px(row as f32 * cell_h + (cell_h - 2.0).max(0.0)),
            ),
            size(px((end_col - start_col) as f32 * cell_w), px(2.0)),
        );
        window.paint_quad(fill(underline, color));
        if hovered_annotation == Some(idx) || session.open_annotation == Some(idx) {
            active_annotation = Some(idx);
        }
    }
    if let Some(idx) = active_annotation {
        if let Some(ann) = session.annotations.get(idx) {
            let row = (ann.abs_line - visible_top) as usize;
            let message: String = ann.message.chars().take(80).collect();
            let style = RunStyle {
                bold: false,
                italic: false,
                color: hsla(theme.foreground),
                underline: None,
                strikethrough: false,
            };
            let run = style.make_run(message.len(), font_family, fallbacks);
            let shaped = window.text_system().shape_line(
                message.into(),
                metrics.font_size,
                &[run],
                None,
            );
            let width = (f32::from(shaped.width()) + 20.0)
                .min((f32::from(bounds.size.width) - 24.0).max(40.0));
            let height = px(cell_h + 14.0);
            let x = (bounds.right() - px(22.0) - px(width)).max(bounds.left() + px(8.0));
            let y = (origin.y + px(row as f32 * cell_h))
                .min(bounds.bottom() - height - px(6.0))
                .max(bounds.top() + px(6.0));
            let rect = Bounds::new(point(x, y), size(px(width), height));
            window.paint_quad(quad(
                rect,
                px(6.0),
                hsla(theme.tab_bar_background),
                px(1.0),
                hsla(theme.mark_command),
                BorderStyle::default(),
            ));
            let _ = shaped.paint(
                point(x + px(10.0), y + px(7.0)),
                metrics.height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }

    // Cmd+Hover underline for clickable URLs and file:line targets.
    if let Some(spans) = hovered_link {
        let color = hsla(theme.mark_prompt);
        for &(row, start_col, end_col) in spans {
            if row >= session.rows || end_col <= start_col {
                continue;
            }
            let underline = Bounds::new(
                point(
                    origin.x + px(start_col as f32 * cell_w),
                    origin.y + px(row as f32 * cell_h + (cell_h - 1.5).max(0.0)),
                ),
                size(px((end_col - start_col) as f32 * cell_w), px(1.5)),
            );
            window.paint_quad(fill(underline, color));
        }
    }

    // Inline command-block execution duration & exit-status badges (OSC 133).
    for block in &session.command_blocks {
        let Some(duration_ms) = block.duration_ms else {
            continue;
        };
        let anchor_line = block.prompt_abs_line;
        if anchor_line < visible_top || anchor_line >= visible_bottom {
            continue;
        }
        let row = (anchor_line - visible_top) as usize;
        let exit = block.exit_code.unwrap_or(0);
        let dur_str = format_duration_ms(duration_ms);
        let label = if exit == 0 {
            format!("✓ {dur_str}")
        } else {
            format!("✗ {exit} · {dur_str}")
        };
        let color = hsla(if exit == 0 {
            theme.ansi[2]
        } else {
            theme.ansi[1]
        });
        let pill_bg = Hsla {
            a: 0.14,
            ..color
        };
        let badge_font_size = px((f32::from(metrics.font_size) * 0.85).max(10.0));
        let style = RunStyle {
            bold: false,
            italic: false,
            color: Hsla { a: 0.85, ..color },
            underline: None,
            strikethrough: false,
        };
        let run = style.make_run(label.len(), font_family, fallbacks);
        let shaped = window.text_system().shape_line(
            label.into(),
            badge_font_size,
            &[run],
            None,
        );
        let pill_w = shaped.width() + px(10.0);
        let pill_h = px((cell_h - 2.0).max(12.0));
        let pill_x = bounds.right() - pill_w - px(12.0);
        let pill_y = origin.y + px(row as f32 * cell_h + 1.0);
        if pill_x > bounds.left() + px(40.0) {
            window.paint_quad(quad(
                Bounds::new(point(pill_x, pill_y), size(pill_w, pill_h)),
                px(4.0),
                pill_bg,
                px(0.0),
                pill_bg,
                BorderStyle::default(),
            ));
            let _ = shaped.paint(
                point(pill_x + px(5.0), pill_y + px(1.0)),
                pill_h,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }

    // iTerm2 badge.
    if let Some(badge) = session.badge.clone() {
        paint_badge(&badge, bounds, metrics, font_family, window, cx);
    }

    // Subtle dimming overlay on inactive split panes so focus stands out.
    if inactive_dim > 0.001 {
        let dim_color = Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: inactive_dim.clamp(0.0, 0.75),
        };
        window.paint_quad(fill(outer_bounds, dim_color));
    }
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

fn paint_images(
    session: &TerminalSession,
    visible_rows: usize,
    metrics: CellMetrics,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let viewport = OverlayViewport {
        cell_width: f32::from(metrics.width),
        cell_height: f32::from(metrics.height),
        origin_x: f32::from(bounds.origin.x),
        origin_y: f32::from(bounds.origin.y),
        history_size: session.term.lines_evicted() as i64 + session.term.history_size() as i64,
        display_offset: session.term.display_offset() as i64,
        screen_lines: visible_rows as i64,
    };
    let graphics = &session.term.graphics;

    for placement in &graphics.atlas_placements {
        let Some(image) = session.images.get(&placement.image_key) else {
            continue;
        };
        let Some(geometry) = atlas_overlay_geometry(placement, &viewport) else {
            continue;
        };
        paint_geometry(image, geometry, window);
    }

    let mut kitty: Vec<_> = graphics.kitty_placements.values().collect();
    kitty.sort_by_key(|p| (p.z_index, p.image_id, p.placement_id));
    for placement in kitty {
        let Some(image) = session.images.get(&u64::from(placement.image_id)) else {
            continue;
        };
        let image_size = image.size(0);
        let Some(geometry) = kitty_overlay_geometry(
            placement,
            image_size.width.0.max(0) as usize,
            image_size.height.0.max(0) as usize,
            &viewport,
        ) else {
            continue;
        };
        paint_geometry(image, geometry, window);
    }
}

fn paint_geometry(image: &Arc<RenderImage>, geometry: KittyOverlayGeometry, window: &mut Window) {
    let [u0, v0, u1, v1] = geometry.source_rect;
    let (du, dv) = (u1 - u0, v1 - v0);
    if geometry.width <= 0.0 || geometry.height <= 0.0 || du <= 0.0 || dv <= 0.0 {
        return;
    }
    let whole = Bounds::new(
        point(
            px(geometry.x - u0 * geometry.width / du),
            px(geometry.y - v0 * geometry.height / dv),
        ),
        size(px(geometry.width / du), px(geometry.height / dv)),
    );
    let visible = Bounds::new(
        point(px(geometry.x), px(geometry.y)),
        size(px(geometry.width), px(geometry.height)),
    );
    let _ = window.paint_image(visible, whole, Corners::default(), image.clone(), 0, false);
}

fn paint_message(
    message: &str,
    bounds: Bounds<Pixels>,
    metrics: CellMetrics,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let font = Font {
        family: "Menlo".into(),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        features: FontFeatures::default(),
        fallbacks: None,
    };
    let text = message.to_string();
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(text.into(), metrics.font_size, &[run], None);
    let origin = bounds.origin + point(px(12.0), px(12.0));
    let _ = shaped.paint(origin, metrics.height, TextAlign::Left, None, window, cx);
}

fn paint_badge(
    badge: &str,
    bounds: Bounds<Pixels>,
    metrics: CellMetrics,
    font_family: &SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    let font = Font {
        family: font_family.clone(),
        weight: FontWeight::BOLD,
        style: FontStyle::Normal,
        features: FontFeatures::default(),
        fallbacks: None,
    };
    let text = badge.to_string();
    let run = TextRun {
        len: text.len(),
        font,
        color: Hsla { a: 0.55, ..hsla(Rgb::from_hex(0xffffff)) },
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let size_px = px(f32::from(metrics.font_size) * 3.0);
    let shaped = window
        .text_system()
        .shape_line(text.clone().into(), size_px, &[run], None);
    let width = shaped.width();
    let origin = point(
        bounds.right() - width - px(24.0),
        bounds.bottom() - size_px - px(16.0),
    );
    let _ = shaped.paint(origin, size_px, TextAlign::Left, None, window, cx);
}

#[allow(dead_code)]
fn _assert_point(_: Point<Pixels>) {}
