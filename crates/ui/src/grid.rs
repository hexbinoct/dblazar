//! The result grid: custom-painted and virtualised like gridcraft's sheet. Only the visible
//! cells are laid out and painted each frame, the scroll position is an `f64` row offset
//! (egui's f32 scroll areas lose precision past ~800k rows), and the scrollbars are our own.
//! Cost per frame is O(visible cells) whether the result has 50 rows or 1 000 000.
//!
//! Mouse: click / drag / shift-click to select, click the row gutter for whole rows, click a
//! header to sort (asc → desc → off), drag a header edge to resize, double-click the edge to
//! auto-fit, double-click a cell to open the value viewer, right-click for a menu.
//! Keys (when focused): arrows / PageUp / PageDown / Home / End (+Ctrl, +Shift), Ctrl+A,
//! Ctrl+C (TSV, NULL as NULL — pastes straight into a spreadsheet).

use std::sync::Arc;

use egui::{
    Align2, CornerRadius, CursorIcon, Event, EventFilter, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

use dblazar_core::result::ResultSet;

use crate::theme::{self, Theme};

const MIN_COL_W: f32 = 40.0;
const MAX_AUTO_COL_W: f32 = 480.0;
const SCROLLBAR: f32 = 10.0;
const RESIZE_GRIP: f32 = 4.0;
/// Characters laid out per cell at most (the viewer shows everything).
const MAX_CELL_CHARS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sel {
    /// (display row, column)
    anchor: (usize, usize),
    cursor: (usize, usize),
    /// Selected from the row gutter: all columns.
    rows: bool,
}

impl Sel {
    fn rows_range(&self) -> (usize, usize) {
        (self.anchor.0.min(self.cursor.0), self.anchor.0.max(self.cursor.0))
    }
    fn cols_range(&self, ncols: usize) -> (usize, usize) {
        if self.rows {
            (0, ncols.saturating_sub(1))
        } else {
            (self.anchor.1.min(self.cursor.1), self.anchor.1.max(self.cursor.1))
        }
    }
    fn contains(&self, r: usize, c: usize, ncols: usize) -> bool {
        let (r0, r1) = self.rows_range();
        let (c0, c1) = self.cols_range(ncols);
        r >= r0 && r <= r1 && c >= c0 && c <= c1
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    None,
    Select,
    SelectRows,
    Resize { col: usize, start_x: f32, start_w: f32 },
    VThumb { grab: f32 },
    HThumb { grab: f32 },
}

/// What the grid did this frame that the app may want to announce.
#[derive(Debug, Default)]
pub struct GridOutput {
    /// Text was copied (cell count).
    pub copied: Option<usize>,
}

/// One result set on screen, with its view state.
pub struct GridView {
    pub set: Arc<ResultSet>,
    order: Option<Vec<u32>>,
    sort: Option<(usize, bool)>,
    widths: Vec<f32>,
    widths_for_font: f32,
    /// First visible display row, fractional (smooth scrolling).
    top: f64,
    left: f32,
    sel: Option<Sel>,
    drag: Drag,
    viewer: Option<(usize, usize)>,
    id: egui::Id,
}

/// Geometry of one frame.
struct Geo {
    header: Rect,
    gutter: Rect,
    body: Rect,
    vbar: Rect,
    hbar: Rect,
    row_h: f32,
    total_w: f32,
}

impl Geo {
    fn visible_rows(&self) -> f64 {
        f64::from((self.body.height() / self.row_h).max(1.0))
    }
}

impl GridView {
    pub fn new(set: Arc<ResultSet>, id: egui::Id) -> Self {
        GridView {
            set,
            order: None,
            sort: None,
            widths: Vec::new(),
            widths_for_font: 0.0,
            top: 0.0,
            left: 0.0,
            sel: None,
            drag: Drag::None,
            viewer: None,
            id,
        }
    }

    /// The selection's active cell (display row, column), if any.
    #[cfg(test)]
    pub(crate) fn cursor(&self) -> Option<(usize, usize)> {
        self.sel.map(|s| s.cursor)
    }

    fn rows(&self) -> usize {
        self.set.row_count()
    }

    fn cols(&self) -> usize {
        self.set.col_count()
    }

    /// Data row behind a display row (after sorting).
    fn data_row(&self, display: usize) -> usize {
        match &self.order {
            Some(o) => o.get(display).map_or(display, |&r| r as usize),
            None => display,
        }
    }

    fn sort_by(&mut self, col: usize) {
        self.sort = match self.sort {
            Some((c, true)) if c == col => Some((col, false)),
            Some((c, false)) if c == col => None,
            _ => Some((col, true)),
        };
        self.order = self.sort.map(|(c, asc)| self.set.sorted_order(c, asc));
    }

    fn measure(&mut self, char_w: f32, font_size: f32) {
        if self.widths.len() == self.cols() && (self.widths_for_font - font_size).abs() < 0.01 {
            return;
        }
        self.widths = (0..self.cols())
            .map(|c| ((self.set.sample_width_chars(c, 400) as f32) * char_w + 22.0).clamp(MIN_COL_W, MAX_AUTO_COL_W))
            .collect();
        self.widths_for_font = font_size;
    }

    fn autofit(&mut self, col: usize, char_w: f32) {
        if let Some(w) = self.widths.get_mut(col) {
            *w = ((self.set.sample_width_chars(col, 5000) as f32) * char_w + 22.0).clamp(MIN_COL_W, 1200.0);
        }
    }

    fn col_x(&self, col: usize) -> f32 {
        self.widths.iter().take(col).sum()
    }

    fn col_at(&self, x_content: f32) -> Option<usize> {
        let mut x = 0.0;
        for (c, w) in self.widths.iter().enumerate() {
            if x_content >= x && x_content < x + w {
                return Some(c);
            }
            x += w;
        }
        None
    }

    fn clamp_scroll(&mut self, g: &Geo) {
        let max_top = (self.rows() as f64 - g.visible_rows().floor()).max(0.0);
        self.top = self.top.clamp(0.0, max_top);
        let max_left = (g.total_w - g.body.width()).max(0.0);
        self.left = self.left.clamp(0.0, max_left);
    }

    /// Scroll so display cell (r, c) is fully visible.
    fn reveal(&mut self, r: usize, c: usize, g: &Geo) {
        let rf = r as f64;
        let vis = g.visible_rows().floor().max(1.0);
        if rf < self.top {
            self.top = rf;
        } else if rf + 1.0 > self.top + vis {
            self.top = rf + 1.0 - vis;
        }
        let x = self.col_x(c);
        let w = self.widths.get(c).copied().unwrap_or(0.0);
        if x < self.left {
            self.left = x;
        } else if x + w > self.left + g.body.width() {
            self.left = (x + w - g.body.width()).min(x);
        }
        self.clamp_scroll(g);
    }

    /// Copy the selection as TSV (NULL as the word NULL).
    fn selection_text(&self, with_header: bool) -> Option<(String, usize)> {
        let s = self.sel?;
        let (r0, r1) = s.rows_range();
        let (c0, c1) = s.cols_range(self.cols());
        let rows: Vec<usize> = (r0..=r1).map(|d| self.data_row(d)).collect();
        let n = rows.len() * (c1 - c0 + 1);
        Some((self.set.copy_block(&rows, c0..=c1, with_header), n))
    }

    fn select_all(&mut self) {
        if self.rows() > 0 && self.cols() > 0 {
            self.sel = Some(Sel {
                anchor: (0, 0),
                cursor: (self.rows() - 1, self.cols() - 1),
                rows: false,
            });
        }
    }

    fn geometry(&self, rect: Rect, row_h: f32, char_w: f32) -> Geo {
        let digits = (self.rows().max(1) as f64).log10().floor() as f32 + 1.0;
        let gutter_w = (digits * char_w + 18.0).max(36.0);
        let header_h = row_h + 6.0;
        let total_w: f32 = self.widths.iter().sum();
        let body = Rect::from_min_max(
            pos2(rect.left() + gutter_w, rect.top() + header_h),
            pos2(rect.right() - SCROLLBAR, rect.bottom() - SCROLLBAR),
        );
        Geo {
            header: Rect::from_min_max(pos2(body.left(), rect.top()), pos2(body.right(), rect.top() + header_h)),
            gutter: Rect::from_min_max(pos2(rect.left(), body.top()), pos2(body.left(), body.bottom())),
            vbar: Rect::from_min_max(pos2(body.right(), body.top()), pos2(rect.right(), body.bottom())),
            hbar: Rect::from_min_max(pos2(body.left(), body.bottom()), pos2(body.right(), rect.bottom())),
            body,
            row_h,
            total_w,
        }
    }

    /// Vertical thumb rect for the current scroll position.
    fn vthumb(&self, g: &Geo) -> Option<Rect> {
        let rows = self.rows() as f64;
        let vis = g.visible_rows();
        if rows <= vis {
            return None;
        }
        let track = g.vbar.height();
        let h = ((vis / rows) as f32 * track).clamp(24.0, track);
        let max_top = (rows - vis.floor()).max(1.0);
        let y = g.vbar.top() + ((self.top / max_top) as f32) * (track - h);
        Some(Rect::from_min_size(
            pos2(g.vbar.left() + 1.0, y),
            vec2(g.vbar.width() - 2.0, h),
        ))
    }

    fn hthumb(&self, g: &Geo) -> Option<Rect> {
        let view = g.body.width();
        if g.total_w <= view {
            return None;
        }
        let track = g.hbar.width();
        let w = (view / g.total_w * track).clamp(24.0, track);
        let max_left = (g.total_w - view).max(1.0);
        let x = g.hbar.left() + self.left / max_left * (track - w);
        Some(Rect::from_min_size(
            pos2(x, g.hbar.top() + 1.0),
            vec2(w, g.hbar.height() - 2.0),
        ))
    }

    /// Hit-test a pointer position: display row/col in the body (unclamped row).
    fn cell_at(&self, p: Pos2, g: &Geo) -> (usize, usize) {
        let r = (self.top + f64::from((p.y - g.body.top()) / g.row_h)).floor().max(0.0) as usize;
        let r = r.min(self.rows().saturating_sub(1));
        let x = p.x.clamp(g.body.left(), g.body.right() - 1.0) - g.body.left() + self.left;
        let c = self.col_at(x).unwrap_or(self.cols().saturating_sub(1));
        (r, c)
    }

    /// Show the grid in all the space `ui` has. Returns what happened.
    pub fn show(&mut self, ui: &mut Ui, font_size: f32) -> GridOutput {
        let mut out = GridOutput::default();
        let t = Theme::current(ui.ctx());
        let font = theme::mono(font_size);
        let small = theme::mono((font_size - 2.0).max(8.0));
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0')).max(4.0);
        let row_h = (font_size * 1.55).round().max(16.0);
        self.measure(char_w, font_size);

        // The response must carry `self.id`: the arrow-key focus lock below is keyed on
        // it. With an auto id the lock never applied, so egui also treated every arrow
        // as focus navigation and Left handed focus to the sidebar.
        let id = self.id;
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let response = ui.interact(rect, id, Sense::click_and_drag());
        let g = self.geometry(rect, row_h, char_w);
        if response.clicked() || response.drag_started() || response.secondary_clicked() {
            response.request_focus();
        }
        let focused = response.has_focus();
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    EventFilter {
                        vertical_arrows: true,
                        horizontal_arrows: true,
                        tab: false,
                        escape: false,
                    },
                )
            });
        }

        // ---------- wheel
        if response.hovered() {
            let (d, shift) = ui.input(|i| (i.smooth_scroll_delta, i.modifiers.shift));
            if d != egui::Vec2::ZERO {
                if shift && d.x == 0.0 {
                    self.left -= d.y;
                } else {
                    self.top -= f64::from(d.y / row_h);
                    self.left -= d.x;
                }
            }
        }

        // ---------- pointer
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let (pressed, shift, released) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.modifiers.shift,
                i.pointer.primary_released(),
            )
        });
        let hover = ui.input(|i| i.pointer.hover_pos());
        let mut resize_hover = None;
        if let Some(h) = hover.filter(|h| g.header.contains(*h)) {
            let x = h.x - g.header.left() + self.left;
            let mut edge = 0.0;
            for (c, w) in self.widths.iter().enumerate() {
                edge += w;
                if (x - edge).abs() <= RESIZE_GRIP {
                    resize_hover = Some(c);
                }
            }
        }
        if resize_hover.is_some() || matches!(self.drag, Drag::Resize { .. }) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }

        if pressed
            && response.hovered()
            && let Some(p) = pointer
        {
            if let Some(c) = resize_hover {
                self.drag = Drag::Resize {
                    col: c,
                    start_x: p.x,
                    start_w: self.widths.get(c).copied().unwrap_or(80.0),
                };
            } else if g.vbar.contains(p) {
                match self.vthumb(&g) {
                    Some(th) if th.contains(p) => self.drag = Drag::VThumb { grab: p.y - th.top() },
                    Some(th) => {
                        let page = g.visible_rows().floor().max(1.0);
                        self.top += if p.y < th.top() { -page } else { page };
                    }
                    None => {}
                }
            } else if g.hbar.contains(p) {
                match self.hthumb(&g) {
                    Some(th) if th.contains(p) => self.drag = Drag::HThumb { grab: p.x - th.left() },
                    Some(th) => {
                        self.left += if p.x < th.left() {
                            -g.body.width()
                        } else {
                            g.body.width()
                        }
                    }
                    None => {}
                }
            } else if g.gutter.contains(p) && self.rows() > 0 {
                let (r, _) = self.cell_at(pos2(g.body.left(), p.y), &g);
                let anchor = if shift {
                    self.sel.map_or((r, 0), |s| s.anchor)
                } else {
                    (r, 0)
                };
                self.sel = Some(Sel {
                    anchor,
                    cursor: (r, self.cols().saturating_sub(1)),
                    rows: true,
                });
                self.drag = Drag::SelectRows;
            } else if g.body.contains(p) && self.rows() > 0 && self.cols() > 0 {
                let cell = self.cell_at(p, &g);
                let anchor = if shift {
                    self.sel.map_or(cell, |s| s.anchor)
                } else {
                    cell
                };
                self.sel = Some(Sel {
                    anchor,
                    cursor: cell,
                    rows: false,
                });
                self.drag = Drag::Select;
            } else if p.x < g.body.left() && p.y < g.body.top() {
                self.select_all();
            }
        }

        if let Some(p) = pointer.filter(|_| ui.input(|i| i.pointer.primary_down())) {
            match self.drag {
                Drag::Resize { col, start_x, start_w } => {
                    if let Some(w) = self.widths.get_mut(col) {
                        *w = (start_w + p.x - start_x).max(MIN_COL_W);
                    }
                }
                Drag::VThumb { grab } => {
                    if let Some(th) = self.vthumb(&g) {
                        let track = g.vbar.height() - th.height();
                        let frac = ((p.y - grab - g.vbar.top()) / track.max(1.0)).clamp(0.0, 1.0);
                        self.top = f64::from(frac) * (self.rows() as f64 - g.visible_rows().floor()).max(0.0);
                    }
                }
                Drag::HThumb { grab } => {
                    if let Some(th) = self.hthumb(&g) {
                        let track = g.hbar.width() - th.width();
                        let frac = ((p.x - grab - g.hbar.left()) / track.max(1.0)).clamp(0.0, 1.0);
                        self.left = frac * (g.total_w - g.body.width()).max(0.0);
                    }
                }
                Drag::Select | Drag::SelectRows => {
                    // Auto-scroll when dragging past the edges.
                    if p.y < g.body.top() {
                        self.top -= 1.0;
                    } else if p.y > g.body.bottom() {
                        self.top += 1.0;
                    }
                    if p.x > g.body.right() {
                        self.left += 20.0;
                    } else if p.x < g.body.left() && self.drag == Drag::Select {
                        self.left -= 20.0;
                    }
                    self.clamp_scroll(&g);
                    let (r, c) = self.cell_at(p, &g);
                    let cursor = if self.drag == Drag::SelectRows {
                        (r, self.cols().saturating_sub(1))
                    } else {
                        (r, c)
                    };
                    if let Some(s) = self.sel.as_mut() {
                        s.cursor = cursor;
                    }
                    ui.ctx().request_repaint();
                }
                Drag::None => {}
            }
        }
        if released {
            // A click on a header (not an edge) sorts.
            if let (Drag::None, Some(p)) = (self.drag, pointer)
                && response.clicked()
                && g.header.contains(p)
                && resize_hover.is_none()
                && let Some(c) = self.col_at(p.x - g.header.left() + self.left)
            {
                self.sort_by(c);
            }
            self.drag = Drag::None;
        }
        if response.double_clicked()
            && let Some(p) = pointer
        {
            if let Some(c) = resize_hover {
                self.autofit(c, char_w);
            } else if g.body.contains(p) && self.rows() > 0 {
                self.viewer = Some(self.cell_at(p, &g));
            }
        }

        // ---------- keyboard
        if focused {
            let rows = self.rows();
            let cols = self.cols();
            let page = g.visible_rows().floor().max(1.0) as usize;
            let (copy, keys) = ui.input(|i| {
                let copy = i.events.iter().any(|e| matches!(e, Event::Copy));
                let mut keys = Vec::new();
                for e in &i.events {
                    if let Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = e
                    {
                        keys.push((*key, *modifiers));
                    }
                }
                (copy, keys)
            });
            if copy && let Some((text, n)) = self.selection_text(false) {
                ui.ctx().copy_text(text);
                out.copied = Some(n);
            }
            for (key, m) in keys {
                if rows == 0 || cols == 0 {
                    break;
                }
                if key == Key::A && m.command {
                    self.select_all();
                    continue;
                }
                let cur = self.sel.map_or((0, 0), |s| s.cursor);
                let next = match key {
                    Key::ArrowUp => Some((cur.0.saturating_sub(1), cur.1)),
                    Key::ArrowDown => Some(((cur.0 + 1).min(rows - 1), cur.1)),
                    Key::ArrowLeft => Some((cur.0, cur.1.saturating_sub(1))),
                    Key::ArrowRight => Some((cur.0, (cur.1 + 1).min(cols - 1))),
                    Key::PageUp => Some((cur.0.saturating_sub(page), cur.1)),
                    Key::PageDown => Some(((cur.0 + page).min(rows - 1), cur.1)),
                    Key::Home if m.command => Some((0, 0)),
                    Key::End if m.command => Some((rows - 1, cols - 1)),
                    Key::Home => Some((cur.0, 0)),
                    Key::End => Some((cur.0, cols - 1)),
                    Key::Enter => {
                        self.viewer = Some(cur);
                        None
                    }
                    Key::Escape => {
                        self.sel = None;
                        None
                    }
                    _ => None,
                };
                if let Some(n) = next {
                    let anchor = if m.shift { self.sel.map_or(n, |s| s.anchor) } else { n };
                    self.sel = Some(Sel {
                        anchor,
                        cursor: n,
                        rows: false,
                    });
                    self.reveal(n.0, n.1, &g);
                }
            }
        }
        self.clamp_scroll(&g);

        // ---------- paint
        self.paint(ui, &t, &g, &font, &small, focused);

        // ---------- context menu
        let has_sel = self.sel.is_some();
        let mut copy_req: Option<bool> = None;
        response.context_menu(|ui| {
            if ui.add_enabled(has_sel, egui::Button::new("Copy")).clicked() {
                copy_req = Some(false);
                ui.close();
            }
            if ui
                .add_enabled(has_sel, egui::Button::new("Copy with headers"))
                .clicked()
            {
                copy_req = Some(true);
                ui.close();
            }
            if ui.button("Select all").clicked() {
                self.select_all();
                ui.close();
            }
            if ui.add_enabled(has_sel, egui::Button::new("View value…")).clicked() {
                self.viewer = self.sel.map(|s| s.cursor);
                ui.close();
            }
            ui.separator();
            if let Some(s) = self.sel {
                let c = s.cursor.1;
                if ui.button("Sort ascending").clicked() {
                    self.sort = None;
                    self.sort_by(c);
                    ui.close();
                }
                if ui.button("Sort descending").clicked() {
                    self.sort = Some((c, true));
                    self.sort_by(c);
                    ui.close();
                }
                if ui.button("Auto-fit column").clicked() {
                    self.autofit(c, char_w);
                    ui.close();
                }
            }
            if self.sort.is_some() && ui.button("Clear sort").clicked() {
                self.sort = None;
                self.order = None;
                ui.close();
            }
        });
        if let Some(h) = copy_req
            && let Some((text, n)) = self.selection_text(h)
        {
            ui.ctx().copy_text(text);
            out.copied = Some(n);
        }

        self.show_viewer(ui.ctx(), &t, font_size);
        out
    }

    fn paint(&self, ui: &Ui, t: &Theme, g: &Geo, font: &egui::FontId, small: &egui::FontId, focused: bool) {
        let painter = ui.painter_at(g.body.union(g.header).union(g.gutter).union(g.vbar).union(g.hbar));
        let rows = self.rows();
        let ncols = self.cols();
        painter.rect_filled(g.body.union(g.gutter), CornerRadius::ZERO, t.surface);

        let first = self.top.floor().max(0.0) as usize;
        let frac = (self.top - self.top.floor()) as f32;
        let count = (g.body.height() / g.row_h).ceil() as usize + 2;
        let body_p = painter.with_clip_rect(g.body);
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| g.body.contains(*p));

        // visible columns
        let mut vis_cols: Vec<(usize, f32, f32)> = Vec::new(); // (col, screen x, width)
        let mut x = g.body.left() - self.left;
        for (c, &w) in self.widths.iter().enumerate() {
            if x > g.body.right() {
                break;
            }
            if x + w >= g.body.left() {
                vis_cols.push((c, x, w));
            }
            x += w;
        }
        let content_right = x.min(g.body.right());

        for i in 0..count {
            let disp = first + i;
            if disp >= rows {
                break;
            }
            let y = g.body.top() + (i as f32 - frac) * g.row_h;
            let row_rect = Rect::from_min_max(pos2(g.body.left(), y), pos2(content_right, y + g.row_h));
            if hover.is_some_and(|h| row_rect.contains(h)) {
                body_p.rect_filled(row_rect, CornerRadius::ZERO, t.row_hover);
            } else if disp % 2 == 1 {
                body_p.rect_filled(row_rect, CornerRadius::ZERO, t.row_alt);
            }
            let data_row = self.data_row(disp);
            for &(c, cx, w) in &vis_cols {
                let cell = Rect::from_min_size(pos2(cx, y), vec2(w, g.row_h));
                if self.sel.is_some_and(|s| s.contains(disp, c, ncols)) {
                    body_p.rect_filled(cell, CornerRadius::ZERO, t.selection);
                }
                let numeric = self.set.columns.get(c).is_some_and(|m| m.numeric);
                let clip = body_p.with_clip_rect(cell.shrink2(vec2(5.0, 0.0)).intersect(g.body));
                match self.set.cell(data_row, c) {
                    None => {
                        clip.text(
                            pos2(cell.left() + 6.0, cell.center().y),
                            Align2::LEFT_CENTER,
                            "NULL",
                            small.clone(),
                            t.null,
                        );
                    }
                    Some(text) => {
                        let shown = display_text(text);
                        if numeric {
                            clip.text(
                                pos2(cell.right() - 6.0, cell.center().y),
                                Align2::RIGHT_CENTER,
                                shown,
                                font.clone(),
                                t.numeric,
                            );
                        } else {
                            clip.text(
                                pos2(cell.left() + 6.0, cell.center().y),
                                Align2::LEFT_CENTER,
                                shown,
                                font.clone(),
                                t.text,
                            );
                        }
                    }
                }
            }
        }
        // column separators
        for &(_, cx, w) in &vis_cols {
            body_p.line_segment(
                [pos2(cx + w, g.body.top()), pos2(cx + w, g.body.bottom())],
                Stroke::new(1.0, t.border_soft),
            );
        }
        // selection outline + cursor
        if let Some(s) = self.sel {
            let (r0, r1) = s.rows_range();
            let (c0, c1) = s.cols_range(ncols);
            let top = g.body.top() + ((r0 as f64 - self.top) as f32) * g.row_h;
            let bottom = g.body.top() + ((r1 as f64 + 1.0 - self.top) as f32) * g.row_h;
            let left = g.body.left() + self.col_x(c0) - self.left;
            let right = g.body.left() + self.col_x(c1 + 1) - self.left;
            let r = Rect::from_min_max(pos2(left, top), pos2(right, bottom));
            body_p.rect_stroke(
                r,
                CornerRadius::ZERO,
                Stroke::new(1.0, t.accent.gamma_multiply(if focused { 1.0 } else { 0.5 })),
                StrokeKind::Inside,
            );
            let (cr, cc) = s.cursor;
            let ct = g.body.top() + ((cr as f64 - self.top) as f32) * g.row_h;
            let cl = g.body.left() + self.col_x(cc) - self.left;
            let cw = self.widths.get(cc).copied().unwrap_or(0.0);
            if !s.rows {
                body_p.rect_stroke(
                    Rect::from_min_size(pos2(cl, ct), vec2(cw, g.row_h)),
                    CornerRadius::ZERO,
                    Stroke::new(1.5, t.accent2),
                    StrokeKind::Inside,
                );
            }
        }

        // header
        let head_p = painter.with_clip_rect(g.header);
        head_p.rect_filled(g.header, CornerRadius::ZERO, t.raised);
        for &(c, cx, w) in &vis_cols {
            let r = Rect::from_min_size(pos2(cx, g.header.top()), vec2(w, g.header.height()));
            let in_sel = self.sel.is_some_and(|s| {
                let (c0, c1) = s.cols_range(ncols);
                c >= c0 && c <= c1
            });
            if in_sel {
                head_p.rect_filled(r, CornerRadius::ZERO, t.selection.gamma_multiply(0.7));
            }
            let Some(meta) = self.set.columns.get(c) else { continue };
            let clip = head_p.with_clip_rect(r.shrink2(vec2(6.0, 0.0)));
            let name_rect = clip.text(
                pos2(r.left() + 7.0, r.center().y),
                Align2::LEFT_CENTER,
                &meta.name,
                font.clone(),
                t.text,
            );
            if !meta.type_name.is_empty() {
                clip.text(
                    pos2(name_rect.right() + 6.0, r.center().y + 1.0),
                    Align2::LEFT_CENTER,
                    &meta.type_name,
                    small.clone(),
                    t.text_faint,
                );
            }
            if let Some((sc, asc)) = self.sort
                && sc == c
            {
                clip.text(
                    pos2(r.right() - 8.0, r.center().y),
                    Align2::RIGHT_CENTER,
                    if asc { "▲" } else { "▼" },
                    small.clone(),
                    t.accent2,
                );
            }
            head_p.line_segment(
                [pos2(r.right(), r.top() + 3.0), pos2(r.right(), r.bottom() - 3.0)],
                Stroke::new(1.0, t.border),
            );
        }
        theme::neon_line(
            &painter,
            t,
            pos2(g.gutter.left(), g.header.bottom()),
            pos2(g.body.right(), g.header.bottom()),
            t.accent.gamma_multiply(0.7),
            1.0,
        );

        // corner + gutter
        let corner = Rect::from_min_max(
            pos2(g.gutter.left(), g.header.top()),
            pos2(g.gutter.right(), g.header.bottom()),
        );
        painter.rect_filled(corner, CornerRadius::ZERO, t.raised);
        painter.text(corner.center(), Align2::CENTER_CENTER, "#", small.clone(), t.text_faint);
        let gut_p = painter.with_clip_rect(g.gutter);
        gut_p.rect_filled(g.gutter, CornerRadius::ZERO, t.panel);
        for i in 0..count {
            let disp = first + i;
            if disp >= rows {
                break;
            }
            let y = g.gutter.top() + (i as f32 - frac) * g.row_h;
            let r = Rect::from_min_size(pos2(g.gutter.left(), y), vec2(g.gutter.width(), g.row_h));
            let sel = self.sel.is_some_and(|s| {
                let (r0, r1) = s.rows_range();
                disp >= r0 && disp <= r1
            });
            if sel {
                gut_p.rect_filled(r, CornerRadius::ZERO, t.selection);
            }
            gut_p.text(
                pos2(r.right() - 6.0, r.center().y),
                Align2::RIGHT_CENTER,
                (disp + 1).to_string(),
                small.clone(),
                if sel { t.accent } else { t.text_faint },
            );
        }
        painter.line_segment(
            [
                pos2(g.gutter.right(), g.header.top()),
                pos2(g.gutter.right(), g.gutter.bottom()),
            ],
            Stroke::new(1.0, t.border),
        );

        // scrollbars
        // (fill each strip separately: the union of the two would cover the whole body)
        painter.rect_filled(g.vbar, CornerRadius::ZERO, t.panel);
        painter.rect_filled(g.hbar, CornerRadius::ZERO, t.panel);
        painter.rect_filled(
            Rect::from_min_max(g.vbar.left_bottom(), pos2(g.vbar.right(), g.hbar.bottom())),
            CornerRadius::ZERO,
            t.panel,
        );
        if let Some(th) = self.vthumb(g) {
            let hot = matches!(self.drag, Drag::VThumb { .. })
                || ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| th.contains(p));
            painter.rect_filled(
                th.shrink2(vec2(1.0, 0.0)),
                CornerRadius::same(2),
                if hot { t.accent } else { t.border },
            );
        }
        if let Some(th) = self.hthumb(g) {
            let hot = matches!(self.drag, Drag::HThumb { .. })
                || ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| th.contains(p));
            painter.rect_filled(
                th.shrink2(vec2(0.0, 1.0)),
                CornerRadius::same(2),
                if hot { t.accent } else { t.border },
            );
        }

        if rows == 0 {
            painter.text(
                g.body.center(),
                Align2::CENTER_CENTER,
                "(no rows)",
                font.clone(),
                t.text_faint,
            );
        }
    }

    fn show_viewer(&mut self, ctx: &egui::Context, t: &Theme, font_size: f32) {
        let Some((r, c)) = self.viewer else { return };
        let data_row = self.data_row(r);
        let col = self.set.columns.get(c).map(|m| m.name.clone()).unwrap_or_default();
        let value = self.set.cell(data_row, c).map(str::to_string);
        let mut open = true;
        let mut shown = match &value {
            Some(v) => pretty_json(v).unwrap_or_else(|| v.clone()),
            None => "NULL".to_string(),
        };
        egui::Window::new(format!("{col} · row {}", r + 1))
            .id(self.id.with("viewer"))
            .open(&mut open)
            .default_size(vec2(560.0, 340.0))
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{} chars", value.as_ref().map_or(0, |v| v.chars().count())))
                            .color(t.text_faint),
                    );
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(value.clone().unwrap_or_default());
                    }
                });
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut shown)
                            .font(theme::mono(font_size))
                            .desired_width(f32::INFINITY)
                            .interactive(true),
                    );
                });
            });
        if !open {
            self.viewer = None;
        }
    }
}

/// What a cell shows: one line (newlines/tabs as spaces), at most MAX_CELL_CHARS.
fn display_text(text: &str) -> String {
    let mut s: String = text
        .chars()
        .take(MAX_CELL_CHARS)
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect();
    if text.chars().nth(MAX_CELL_CHARS).is_some() {
        s.push('…');
    }
    s
}

/// Pretty-print a value that is JSON (object/array), for the viewer.
fn pretty_json(v: &str) -> Option<String> {
    let t = v.trim_start();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(v).ok()?;
    serde_json::to_string_pretty(&parsed).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dblazar_core::result::{ColumnMeta, ResultSetBuilder};

    fn set(rows: usize) -> Arc<ResultSet> {
        let mut b = ResultSetBuilder::new(vec![
            ColumnMeta {
                name: "id".into(),
                type_name: "int".into(),
                numeric: true,
            },
            ColumnMeta {
                name: "name".into(),
                type_name: "nvarchar".into(),
                numeric: false,
            },
        ]);
        for i in 0..rows {
            b.push_display(i).ok();
            if i % 7 == 0 {
                b.push_null().ok()
            } else {
                b.push_str(&format!("row {i}")).ok()
            };
        }
        Arc::new(b.finish(false))
    }

    #[test]
    fn display_text_is_one_line_and_capped() {
        assert_eq!(display_text("a\nb\tc"), "a b c");
        let long = "x".repeat(1000);
        assert_eq!(display_text(&long).chars().count(), MAX_CELL_CHARS + 1);
    }

    #[test]
    fn json_is_pretty_printed_for_the_viewer() {
        assert_eq!(pretty_json("{\"a\":1}").as_deref(), Some("{\n  \"a\": 1\n}"));
        assert!(pretty_json("plain").is_none());
        assert!(pretty_json("{broken").is_none());
    }

    #[test]
    fn sort_cycles_and_maps_display_rows() {
        let mut g = GridView::new(set(10), egui::Id::unique("t"));
        g.sort_by(0);
        assert_eq!(g.data_row(0), 0);
        g.sort_by(0);
        assert_eq!(g.data_row(0), 9, "descending");
        g.sort_by(0);
        assert!(g.order.is_none(), "third click clears the sort");
    }

    #[test]
    fn selection_copy_uses_display_order_and_null_word() {
        let mut g = GridView::new(set(10), egui::Id::unique("t"));
        g.sel = Some(Sel {
            anchor: (0, 0),
            cursor: (1, 1),
            rows: false,
        });
        assert_eq!(g.selection_text(false), Some(("0\tNULL\r\n1\trow 1".to_string(), 4)));
        g.sort_by(0);
        g.sort_by(0); // descending
        g.sel = Some(Sel {
            anchor: (0, 0),
            cursor: (0, 0),
            rows: true,
        });
        assert_eq!(
            g.selection_text(true).map(|(s, _)| s),
            Some("id\tname\r\n9\trow 9".to_string())
        );
    }

    #[test]
    fn scrolling_math_handles_a_million_rows() {
        let mut g = GridView::new(set(1_000_000), egui::Id::unique("t"));
        g.widths = vec![80.0, 120.0];
        let geo = g.geometry(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0)), 20.0, 8.0);
        g.top = 2_000_000.0;
        g.clamp_scroll(&geo);
        let vis = geo.visible_rows().floor();
        assert!((g.top - (1_000_000.0 - vis)).abs() < 1e-6, "clamped to the last page");
        g.reveal(999_999, 1, &geo);
        assert!(g.top <= 999_999.0 && g.top + vis >= 1_000_000.0);
        let (r, _) = g.cell_at(pos2(geo.body.left() + 5.0, geo.body.bottom() - 1.0), &geo);
        assert_eq!(r, 999_999, "hit-testing the last row is exact at this depth");
        assert!(g.vthumb(&geo).is_some());
    }
}
