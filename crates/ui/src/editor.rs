//! The SQL editor: egui's TextEdit with DBlazar's syntax colours, a line-number gutter, a
//! marker on the statement Ctrl+Enter would run, and the scope-aware completion popup.
//!
//! Keys: Ctrl+Enter run statement/selection · Ctrl+Shift+Enter / F5 run all (F5 runs the
//! selection if there is one) · Ctrl+Space complete · Ctrl+/ toggle comment · Tab /
//! Shift+Tab indent · Enter keeps indentation. In the popup: ↑ ↓ PgUp PgDn, Enter or Tab
//! to accept, Esc to close. Right-click opens the usual menu (run, undo/redo, cut/copy/
//! paste/delete, select all, comment, upper/lower case); a right-click outside the
//! selection moves the caret there first.
//!
//! **Smooth caret** (setting): egui's own caret and selection fill are hidden and DBlazar paints
//! them, the caret at a [`CaretAnim`] position that chases the real one, the selection from
//! its anchor to that animated caret (so Shift/Ctrl+Shift+arrows grow it smoothly). Only
//! explicit moves animate — arrows, Ctrl+arrows, Home/End, PgUp/PgDn, clicks. Typing,
//! edits, font changes, mouse drags and jumps longer than the view snap, because a caret that
//! trails behind typed text reads as lag (VS Code's `explicit` mode; JetBrains' "typing must
//! feel instantaneous"). Frames are requested only while the caret is moving.

use std::hash::{Hash, Hasher};
use std::ops::Range;

use egui::text::{CCursor, CCursorRange, LayoutJob};
use egui::{
    Align2, Color32, CornerRadius, Event, EventFilter, FontId, Key, Modifiers, Order, Rect, Sense, Stroke, TextEdit,
    TextFormat, Ui, UiBuilder, pos2, vec2,
};
use egui::{Galley, Pos2, Shape};

use dblazar_core::Dialect;
use dblazar_core::complete::{Item, ItemKind, Request, complete};
use dblazar_core::lexer::{Highlight, highlight};
use dblazar_core::schema::SchemaIndex;
use dblazar_core::split;

use crate::caret_anim::CaretAnim;
use crate::edit_ops::{self, Edit, byte_of, char_of};
use crate::theme::{self, Theme};

/// What the user asked to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunRequest {
    /// A byte range of the text (selection or the statement at the caret).
    Range(Range<usize>),
    All,
}

#[derive(Debug, Default)]
pub struct EditorOutput {
    pub run: Option<RunRequest>,
    pub changed: bool,
}

/// A command picked from the editor's right-click menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Run,
    RunAll,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
    Comment,
    Upper,
    Lower,
}

/// What the right-click menu greys out.
#[derive(Debug, Clone, Copy)]
struct MenuState {
    has_selection: bool,
    can_undo: bool,
    can_redo: bool,
    empty: bool,
}

/// The right-click menu's contents; returns the picked command.
fn editor_menu(ui: &mut Ui, st: MenuState) -> Option<MenuAction> {
    use MenuAction as A;
    ui.set_min_width(220.0);
    let mut pick = None;
    let mut item = |ui: &mut Ui, enabled: bool, label: &str, keys: &str, action: MenuAction| {
        let mut b = egui::Button::new(label);
        if !keys.is_empty() {
            b = b.shortcut_text(keys);
        }
        if ui.add_enabled(enabled, b).clicked() {
            pick = Some(action);
            ui.close();
        }
    };
    let run = if st.has_selection {
        "Run selection"
    } else {
        "Run statement"
    };
    item(ui, !st.empty, run, "Ctrl+Enter", A::Run);
    item(ui, !st.empty, "Run all", "Ctrl+Shift+Enter", A::RunAll);
    ui.separator();
    item(ui, st.can_undo, "Undo", "Ctrl+Z", A::Undo);
    item(ui, st.can_redo, "Redo", "Ctrl+Y", A::Redo);
    ui.separator();
    item(ui, st.has_selection, "Cut", "Ctrl+X", A::Cut);
    item(ui, st.has_selection, "Copy", "Ctrl+C", A::Copy);
    item(ui, true, "Paste", "Ctrl+V", A::Paste);
    item(ui, st.has_selection, "Delete", "Del", A::Delete);
    item(ui, !st.empty, "Select all", "Ctrl+A", A::SelectAll);
    ui.separator();
    item(ui, true, "Toggle comment", "Ctrl+/", A::Comment);
    item(ui, st.has_selection, "Make uppercase", "", A::Upper);
    item(ui, st.has_selection, "Make lowercase", "", A::Lower);
    pick
}

/// Text on the system clipboard (egui itself only sees it through Ctrl+V events).
fn clipboard_text() -> Option<String> {
    match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
        Ok(t) => Some(t),
        Err(e) => {
            log::warn!("paste: clipboard unavailable: {e}");
            None
        }
    }
}

/// (text hash, caret, selection anchor) → the statement Ctrl+Enter would run.
type StmtCache = ((u64, usize, usize), Option<Range<usize>>);

struct Popup {
    items: Vec<Item>,
    selected: usize,
    replace: Range<usize>,
    explicit: bool,
    scroll_selected: bool,
}

pub struct SqlEditor {
    pub text: String,
    pub dialect: Dialect,
    id: egui::Id,
    popup: Option<Popup>,
    job_cache: Option<(u64, LayoutJob)>,
    /// (text hash, caret byte) the popup was computed for.
    popup_sig: (u64, usize),
    /// Statement marker cache: (text hash, caret, selection) → byte range.
    stmt_cache: Option<StmtCache>,
    /// (line, column), 1-based, for the status bar.
    pub caret_pos: (usize, usize),
    /// Text origin relative to the visible text area (last frame); tests check the padding.
    pub(crate) text_inset: egui::Vec2,
    focus_next: bool,
    /// Paint an animated caret/selection instead of egui's (the app copies the setting in).
    pub smooth_caret: bool,
    caret_anim: CaretAnim,
    /// (text hash, font size bits) of the last frame: a change snaps the caret.
    anim_key: (u64, u32),
    /// Selection (anchor, caret) when the right-click menu opened. egui collapses the
    /// TextEdit's selection once the menu takes the pointer, so commands use this one.
    menu_sel: (usize, usize),
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn color_of(t: &Theme, h: Highlight) -> Color32 {
    let s = &t.syntax;
    match h {
        Highlight::Keyword => s.keyword,
        Highlight::Function => s.function,
        Highlight::Type => s.type_,
        Highlight::Identifier => s.ident,
        Highlight::QuotedIdent => s.quoted,
        Highlight::String => s.string,
        Highlight::Number => s.number,
        Highlight::Comment => s.comment,
        Highlight::Variable => s.variable,
        Highlight::Operator => s.operator,
        Highlight::Punctuation => s.punct,
    }
}

/// Padding between the gutter and the text (keeps a column-0 caret off the clip edge).
pub const TEXT_MARGIN: egui::Margin = egui::Margin::symmetric(6, 4);

/// Syntax-coloured layout job for `text`.
pub fn layout_job(text: &str, dialect: Dialect, t: &Theme, font: &FontId) -> LayoutJob {
    let mut job = LayoutJob::default();
    let plain = TextFormat::simple(font.clone(), t.syntax.ident);
    let mut pos = 0usize;
    for (range, h) in highlight(text, dialect) {
        if range.start < pos {
            continue;
        }
        if let (Some(gap), Some(span)) = (text.get(pos..range.start), text.get(range.clone())) {
            job.append(gap, 0.0, plain.clone());
            let mut fmt = TextFormat::simple(font.clone(), color_of(t, h));
            if h == Highlight::Comment {
                fmt.italics = true;
            }
            job.append(span, 0.0, fmt);
            pos = range.end;
        }
    }
    job.append(text.get(pos..).unwrap_or(""), 0.0, plain);
    job.wrap.max_width = f32::INFINITY;
    job
}

impl SqlEditor {
    pub fn new(text: String, dialect: Dialect, id: egui::Id) -> Self {
        SqlEditor {
            text,
            dialect,
            id,
            popup: None,
            job_cache: None,
            popup_sig: (0, usize::MAX),
            stmt_cache: None,
            caret_pos: (1, 1),
            text_inset: egui::Vec2::ZERO,
            focus_next: false,
            smooth_caret: true,
            caret_anim: CaretAnim::default(),
            anim_key: (0, 0),
            menu_sel: (0, 0),
        }
    }

    /// Where the smooth caret is drawn and where it is heading (galley coordinates).
    #[cfg(test)]
    pub(crate) fn caret_anim_state(&self) -> (Option<Pos2>, Pos2) {
        (self.caret_anim.pos(), self.caret_anim.target())
    }

    pub fn id(&self) -> egui::Id {
        self.id
    }

    pub fn request_focus(&mut self) {
        self.focus_next = true;
    }

    /// Current selection as char indices (anchor, caret).
    fn selection(&self, ctx: &egui::Context) -> (usize, usize) {
        let count = self.text.chars().count();
        TextEdit::load_state(ctx, self.id)
            .and_then(|s| s.cursor.char_range())
            .map(|r| {
                let a: usize = r.secondary.index.into();
                let c: usize = r.primary.index.into();
                (a.min(count), c.min(count))
            })
            .unwrap_or((count, count))
    }

    fn set_selection(&self, ctx: &egui::Context, anchor: usize, caret: usize) {
        let mut state = TextEdit::load_state(ctx, self.id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(CCursorRange::two(CCursor::new(anchor), CCursor::new(caret))));
        state.store(ctx, self.id);
    }

    fn apply(&mut self, ctx: &egui::Context, e: Edit) {
        self.text = e.text;
        self.set_selection(ctx, e.anchor, e.caret);
    }

    /// Selected text (bytes) or None.
    pub fn selected_range(&self, ctx: &egui::Context) -> Option<Range<usize>> {
        let (a, c) = self.selection(ctx);
        (a != c).then(|| byte_of(&self.text, a.min(c))..byte_of(&self.text, a.max(c)))
    }

    /// (can undo, can redo) in the TextEdit's own history (the one Ctrl+Z uses).
    fn undo_state(&self, ctx: &egui::Context, sel: (usize, usize)) -> (bool, bool) {
        let Some(state) = TextEdit::load_state(ctx, self.id) else {
            return (false, false);
        };
        let range = CCursorRange::two(CCursor::new(sel.0), CCursor::new(sel.1));
        let undoer = state.undoer();
        let cur = (range, self.text.clone());
        (undoer.has_undo(&cur), undoer.has_redo(&cur))
    }

    /// Step the TextEdit's history back (or forward), exactly like Ctrl+Z / Ctrl+Y.
    fn undo_redo(&mut self, ctx: &egui::Context, redo: bool) -> bool {
        let Some(mut state) = TextEdit::load_state(ctx, self.id) else {
            return false;
        };
        let Some(range) = state.cursor.char_range() else {
            return false;
        };
        let mut undoer = state.undoer();
        let cur = (range, self.text.clone());
        let next = if redo { undoer.redo(&cur) } else { undoer.undo(&cur) }.cloned();
        let Some((range, text)) = next else { return false };
        self.text = text;
        state.cursor.set_char_range(Some(range));
        state.set_undoer(undoer);
        state.store(ctx, self.id);
        true
    }

    /// Carry out a right-click menu command. Returns true when the text changed.
    fn menu_action(&mut self, ctx: &egui::Context, action: MenuAction, out: &mut EditorOutput) -> bool {
        let sel = self.selection(ctx);
        let selected = || {
            self.selected_range(ctx)
                .and_then(|r| self.text.get(r))
                .map(str::to_owned)
        };
        let edit = match action {
            MenuAction::Run => {
                out.run = self.run_target(ctx);
                None
            }
            MenuAction::RunAll => {
                out.run = Some(RunRequest::All);
                None
            }
            MenuAction::Undo | MenuAction::Redo => return self.undo_redo(ctx, action == MenuAction::Redo),
            MenuAction::Copy => {
                if let Some(t) = selected() {
                    ctx.copy_text(t);
                }
                None
            }
            MenuAction::Cut => selected().map(|t| {
                ctx.copy_text(t);
                edit_ops::insert(&self.text, sel, "")
            }),
            MenuAction::Delete => Some(edit_ops::insert(&self.text, sel, "")),
            MenuAction::Paste => clipboard_text().map(|t| edit_ops::insert(&self.text, sel, &t.replace("\r\n", "\n"))),
            MenuAction::SelectAll => {
                self.set_selection(ctx, 0, self.text.chars().count());
                None
            }
            MenuAction::Comment => Some(edit_ops::toggle_comment(&self.text, sel)),
            MenuAction::Upper | MenuAction::Lower => {
                (sel.0 != sel.1).then(|| edit_ops::change_case(&self.text, sel, action == MenuAction::Upper))
            }
        };
        match edit {
            Some(e) if e.text != self.text => {
                self.apply(ctx, e);
                true
            }
            Some(e) => {
                self.set_selection(ctx, e.anchor, e.caret);
                false
            }
            None => false,
        }
    }

    /// Close the completion popup (a dialog opened over the editor).
    pub fn close_popup(&mut self) {
        self.popup = None;
    }

    /// Labels in the open completion popup (for tests and diagnostics).
    pub fn completion_labels(&self) -> Vec<String> {
        self.popup
            .as_ref()
            .map(|p| p.items.iter().map(|i| i.label.clone()).collect())
            .unwrap_or_default()
    }

    /// Select chars `anchor..caret` (tests).
    #[cfg(test)]
    pub(crate) fn set_selection_for_test(&self, ctx: &egui::Context, anchor: usize, caret: usize) {
        self.set_selection(ctx, anchor, caret);
    }

    /// Put the caret at a char index (tests, programmatic edits).
    pub fn set_caret(&self, ctx: &egui::Context, caret: usize) {
        self.set_selection(ctx, caret, caret);
    }

    /// What Ctrl+Enter would run right now: the selection, or the statement at the caret.
    pub fn run_target(&self, ctx: &egui::Context) -> Option<RunRequest> {
        let (a, c) = self.selection(ctx);
        let sel_b = byte_of(&self.text, a.min(c))..byte_of(&self.text, a.max(c));
        split::run_target(&self.text, sel_b, byte_of(&self.text, c), self.dialect).map(RunRequest::Range)
    }

    fn accept(&mut self, ctx: &egui::Context, idx: usize) -> bool {
        let Some(p) = self.popup.take() else { return false };
        let Some(item) = p.items.get(idx) else { return false };
        let r = p.replace.clone();
        if r.end > self.text.len() || !self.text.is_char_boundary(r.start) || !self.text.is_char_boundary(r.end) {
            return false;
        }
        let mut insert = item.insert.clone();
        // Inside [brackets / "quotes": close the quote unless it is already there.
        let before = self.text[..r.start].chars().next_back();
        let after = self.text[r.end..].chars().next();
        let close = match before {
            Some('[') => Some(']'),
            Some('"') => Some('"'),
            _ => None,
        };
        if let Some(cq) = close
            && after != Some(cq)
            && matches!(
                item.kind,
                ItemKind::Column | ItemKind::Table | ItemKind::View | ItemKind::Database | ItemKind::Procedure
            )
        {
            insert.push(cq);
        }
        let mut text = String::with_capacity(self.text.len() + insert.len());
        text.push_str(&self.text[..r.start]);
        text.push_str(&insert);
        text.push_str(&self.text[r.end..]);
        let caret = char_of(&text, r.start + insert.len());
        self.apply(
            ctx,
            Edit {
                text,
                anchor: caret,
                caret,
            },
        );
        self.focus_next = true;
        true
    }

    /// Show the editor filling the available space.
    pub fn show(&mut self, ui: &mut Ui, index: &SchemaIndex, font_size: f32) -> EditorOutput {
        let mut out = EditorOutput::default();
        let ctx = ui.ctx().clone();
        let t = Theme::current(&ctx);
        let id = self.id;
        let font = theme::mono(font_size);
        if self.focus_next {
            ctx.memory_mut(|m| m.request_focus(id));
            self.focus_next = false;
        }
        let focused = ctx.memory(|m| m.has_focus(id));
        if !focused {
            self.popup = None;
        }

        // ---------- keys the editor handles before the TextEdit sees them
        let mut explicit = false;
        if focused {
            let sel = self.selection(&ctx);
            let mut edit: Option<Edit> = None;
            let mut accept: Option<usize> = None;
            ui.input_mut(|i| {
                if let Some(p) = self.popup.as_mut() {
                    let n = p.items.len().max(1);
                    let step = |p: &mut Popup, d: isize| {
                        let cur = p.selected as isize;
                        p.selected = (cur + d).clamp(0, n as isize - 1) as usize;
                        p.scroll_selected = true;
                    };
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        step(p, 1);
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        step(p, -1);
                    }
                    if i.consume_key(Modifiers::NONE, Key::PageDown) {
                        step(p, 10);
                    }
                    if i.consume_key(Modifiers::NONE, Key::PageUp) {
                        step(p, -10);
                    }
                    if i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab) {
                        accept = Some(p.selected);
                    }
                }
                if self.popup.is_some() && i.consume_key(Modifiers::NONE, Key::Escape) {
                    self.popup = None;
                }
                if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter) {
                    out.run = Some(RunRequest::All);
                } else if i.consume_key(Modifiers::COMMAND, Key::Enter) {
                    let caret_b = byte_of(&self.text, sel.1);
                    let sel_b = byte_of(&self.text, sel.0.min(sel.1))..byte_of(&self.text, sel.0.max(sel.1));
                    out.run = split::run_target(&self.text, sel_b, caret_b, self.dialect).map(RunRequest::Range);
                }
                if i.consume_key(Modifiers::NONE, Key::F5) {
                    out.run = Some(if sel.0 != sel.1 {
                        RunRequest::Range(byte_of(&self.text, sel.0.min(sel.1))..byte_of(&self.text, sel.0.max(sel.1)))
                    } else {
                        RunRequest::All
                    });
                }
                if i.consume_key(Modifiers::COMMAND, Key::Space) {
                    explicit = true;
                }
                if i.consume_key(Modifiers::COMMAND, Key::Slash) {
                    edit = Some(edit_ops::toggle_comment(&self.text, sel));
                }
                if accept.is_none() && self.popup.is_none() {
                    if i.consume_key(Modifiers::SHIFT, Key::Tab) {
                        edit = Some(edit_ops::indent(&self.text, sel, true));
                    } else if i.consume_key(Modifiers::NONE, Key::Tab) {
                        edit = Some(edit_ops::indent(&self.text, sel, false));
                    } else if i.consume_key(Modifiers::NONE, Key::Enter) {
                        edit = Some(edit_ops::newline(&self.text, sel));
                    }
                }
            });
            if let Some(idx) = accept
                && self.accept(&ctx, idx)
            {
                out.changed = true;
            }
            if let Some(e) = edit {
                self.apply(&ctx, e);
                self.popup = None;
                out.changed = true;
            }
        }

        // egui's TextEdit puts the caret at the pointer on *any* button press, so a
        // right-click would drop the selection before the menu could act on it.
        let sel_before_press = self.selection(&ctx);

        // ---------- layout: gutter | text
        let avail = ui.available_rect_before_wrap();
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0')).max(4.0);
        let row_h = ui.fonts_mut(|f| f.row_height(&font)).max(8.0);
        let line_count = self.text.split('\n').count().max(1);
        let digits = (line_count as f32).log10().floor() + 1.0;
        let gutter_w = (digits.max(2.0) * char_w + 26.0).round();
        let gutter = Rect::from_min_max(avail.min, pos2(avail.left() + gutter_w, avail.bottom()));
        let text_rect = Rect::from_min_max(pos2(gutter.right(), avail.top()), avail.max);
        ui.allocate_rect(avail, Sense::hover());
        ui.painter().rect_filled(avail, CornerRadius::ZERO, t.surface);
        ui.painter().rect_filled(gutter, CornerRadius::ZERO, t.panel);

        let key = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.text.hash(&mut h);
            t.id.hash(&mut h);
            font_size.to_bits().hash(&mut h);
            self.dialect.hash(&mut h);
            h.finish()
        };
        if self.job_cache.as_ref().is_none_or(|(k, _)| *k != key) {
            self.job_cache = Some((key, layout_job(&self.text, self.dialect, &t, &font)));
        }
        let job = self.job_cache.as_ref().map(|(_, j)| j.clone()).unwrap_or_default();
        let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
            // The cached job matches the buffer except mid-frame edits: rebuild then.
            if buf.as_str().len() == job.text.len() && buf.as_str() == job.text {
                ui.fonts_mut(|f| f.layout_job(job.clone()))
            } else {
                ui.fonts_mut(|f| f.layout_job(layout_job(buf.as_str(), self.dialect, &t, &font)))
            }
        };
        let rows_fill = ((text_rect.height() / row_h).floor() as usize).max(1);
        let filter = EventFilter {
            tab: true,
            horizontal_arrows: true,
            vertical_arrows: true,
            // Keep focus on Esc: egui otherwise drops the editor's focus at the start of the
            // frame, before we can use Esc to close the completion popup — and then
            // Ctrl+Enter / F5 / typing silently went nowhere until the user clicked again.
            escape: true,
        };
        let smooth = self.smooth_caret;
        let caret_style = ui.visuals().text_cursor.clone();
        let sel_fill = ui.visuals().selection.bg_fill;
        let scroll = ui
            .scope_builder(UiBuilder::new().max_rect(text_rect), |ui| {
                egui::ScrollArea::both()
                    .id_salt(id.with("scroll"))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Selection is painted into this slot, under the text.
                        let sel_slot = ui.painter().add(Shape::Noop);
                        if smooth {
                            let v = ui.visuals_mut();
                            v.text_cursor.stroke = Stroke::NONE;
                            v.selection.bg_fill = Color32::TRANSPARENT;
                        }
                        let te = TextEdit::multiline(&mut self.text)
                            .id(id)
                            .font(font.clone())
                            .code_editor()
                            // The padding must live in the frame: egui 0.37 ignores `.margin()`
                            // once a frame is set, which put column 0 on the clip edge and hid
                            // the caret there (empty lines, new tabs).
                            .frame(egui::Frame::NONE.inner_margin(TEXT_MARGIN))
                            .desired_width(f32::INFINITY)
                            .desired_rows(rows_fill)
                            .lock_focus(true)
                            .event_filter(filter)
                            .layouter(&mut layouter)
                            .show(ui);
                        (sel_slot, te)
                    })
            })
            .inner;
        let (sel_slot, te) = scroll.inner;
        let _ = te.response.response.clone().accessible_name("SQL editor");
        let viewport = scroll.inner_rect;
        self.text_inset = te.galley_pos - viewport.min;
        if te.response.response.changed() {
            out.changed = true;
        }

        // ---------- right-click menu
        // A right-press outside the selection leaves egui's caret at the pointer (like
        // VS Code / SSMS); inside it, the selection comes back so Copy/Cut/Run use it.
        let resp = &te.response.response;
        let secondary_press = ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Secondary));
        if secondary_press
            && resp.hovered()
            && let Some(p) = ui.input(|i| i.pointer.interact_pos())
        {
            let at: usize = te.galley.cursor_from_pos(p - te.galley_pos).index.into();
            let (a, c) = sel_before_press;
            if a != c && at >= a.min(c) && at <= a.max(c) {
                self.set_selection(&ctx, a, c);
            }
            self.menu_sel = self.selection(&ctx);
            self.popup = None;
            ctx.request_repaint();
        }
        let menu_state = MenuState {
            has_selection: self.menu_sel.0 != self.menu_sel.1,
            can_undo: false,
            can_redo: false,
            empty: self.text.trim().is_empty(),
        };
        let mut picked = None;
        resp.context_menu(|ui| {
            let (can_undo, can_redo) = self.undo_state(ui.ctx(), self.menu_sel);
            picked = editor_menu(
                ui,
                MenuState {
                    can_undo,
                    can_redo,
                    ..menu_state
                },
            );
        });
        if let Some(action) = picked {
            let (a, c) = self.menu_sel;
            let count = self.text.chars().count();
            self.set_selection(&ctx, a.min(count), c.min(count));
            if self.menu_action(&ctx, action, &mut out) {
                out.changed = true;
                self.popup = None;
            }
            // Clicking the menu took focus from the TextEdit; give it back.
            self.focus_next = true;
            ctx.request_repaint();
        }
        let text_hash = hash_str(&self.text);

        // ---------- smooth caret + selection
        let anim_key = (text_hash, font_size.to_bits());
        let layout_changed = anim_key != self.anim_key;
        self.anim_key = anim_key;
        match te.cursor_range {
            Some(range) if smooth && focused => {
                let now = ui.input(|i| i.time);
                let head = te.galley.pos_from_cursor(range.primary);
                let dragging = ui.input(|i| i.pointer.is_decidedly_dragging());
                let far = self
                    .caret_anim
                    .pos()
                    .is_some_and(|p| (head.min - p).length() > viewport.height());
                if layout_changed || dragging || far {
                    self.caret_anim.snap(head.min, now);
                } else {
                    self.caret_anim.retarget(head.min, now);
                }
                let moving = self.caret_anim.step(now);
                let drawn = self.caret_anim.pos().unwrap_or(head.min);
                let offset = te.galley_pos.to_vec2();
                let painter = ui.painter_at(viewport);
                if range.primary != range.secondary {
                    let anchor = te.galley.pos_from_cursor(range.secondary);
                    let rects =
                        selection_rects(&te.galley, anchor.left_center(), drawn + vec2(0.0, head.height() / 2.0));
                    painter.set(
                        sel_slot,
                        Shape::Vec(
                            rects
                                .into_iter()
                                .map(|r| Shape::rect_filled(r.translate(offset), CornerRadius::ZERO, sel_fill))
                                .collect(),
                        ),
                    );
                }
                if moving {
                    ctx.request_repaint();
                }
                // Visible while moving, then egui's blink cycle, restarted by every move/edit.
                if ui.input(|i| i.focused) {
                    let mut visible = true;
                    if caret_style.blink && !moving {
                        let total = caret_style.on_duration + caret_style.off_duration;
                        let t_in = ((now - self.caret_anim.last_move) % f64::from(total.max(0.01))) as f32;
                        visible = t_in < caret_style.on_duration;
                        let wake = if visible {
                            caret_style.on_duration - t_in
                        } else {
                            total - t_in
                        };
                        ctx.request_repaint_after_secs(wake.max(0.01));
                    }
                    if visible {
                        let top = drawn + offset;
                        painter.line_segment([top, top + vec2(0.0, head.height())], caret_style.stroke);
                    }
                }
            }
            // Unfocused or setting off: forget the drawn spot, so the next show starts there.
            _ => self.caret_anim = CaretAnim::default(),
        }

        // ---------- caret / statement marker / line numbers
        let (sel_a, sel_c) = te
            .cursor_range
            .map(|r| {
                let a: usize = r.secondary.index.into();
                let c: usize = r.primary.index.into();
                (a, c)
            })
            .unwrap_or_else(|| self.selection(&ctx));
        let caret_b = byte_of(&self.text, sel_c);
        let line_of = |b: usize| self.text.get(..b).map_or(0, |s| s.matches('\n').count());
        let caret_line = line_of(caret_b);
        let col = self
            .text
            .get(..caret_b)
            .map_or(0, |s| s.rsplit('\n').next().map_or(0, |l| l.chars().count()));
        self.caret_pos = (caret_line + 1, col + 1);

        let sig = (text_hash, caret_b, byte_of(&self.text, sel_a));
        if self.stmt_cache.as_ref().is_none_or(|(k, _)| *k != sig) {
            let sel_b = byte_of(&self.text, sel_a.min(sel_c))..byte_of(&self.text, sel_a.max(sel_c));
            self.stmt_cache = Some((sig, split::run_target(&self.text, sel_b, caret_b, self.dialect)));
        }
        let stmt_lines = self
            .stmt_cache
            .as_ref()
            .and_then(|(_, r)| r.clone())
            .map(|r| (line_of(r.start), line_of(r.end)));

        let gp = ui.painter_at(gutter.intersect(Rect::from_x_y_ranges(gutter.x_range(), viewport.y_range())));
        let small = theme::mono((font_size - 1.0).max(8.0));
        let mut line = 0usize;
        let mut new_line = true;
        for row in &te.galley.rows {
            let y_top = te.galley_pos.y + row.pos.y;
            let rect = Rect::from_min_size(
                pos2(gutter.left(), y_top),
                vec2(gutter.width(), row.rect().height().max(row_h)),
            );
            if new_line && rect.bottom() >= viewport.top() && rect.top() <= viewport.bottom() {
                let is_caret = line == caret_line && focused;
                if let Some((s0, s1)) = stmt_lines
                    && line >= s0
                    && line <= s1
                {
                    theme::neon_line(
                        &gp,
                        &t,
                        pos2(gutter.right() - 3.0, rect.top()),
                        pos2(gutter.right() - 3.0, rect.bottom()),
                        t.accent2,
                        2.0,
                    );
                }
                gp.text(
                    pos2(gutter.right() - 9.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    (line + 1).to_string(),
                    small.clone(),
                    if is_caret { t.accent } else { t.text_faint },
                );
            }
            if row.ends_with_newline {
                line += 1;
                new_line = true;
            } else {
                new_line = false;
            }
        }
        ui.painter().line_segment(
            [pos2(gutter.right(), avail.top()), pos2(gutter.right(), avail.bottom())],
            Stroke::new(1.0, t.border_soft),
        );
        // caret line band
        if focused && sel_a == sel_c {
            let cr = te
                .galley
                .pos_from_cursor(CCursor::new(sel_c))
                .translate(te.galley_pos.to_vec2());
            let band = Rect::from_x_y_ranges(text_rect.x_range(), cr.y_range()).intersect(viewport);
            ui.painter()
                .rect_filled(band, CornerRadius::ZERO, t.accent.gamma_multiply(0.05));
        }

        // ---------- completion
        let typed = focused && ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_))));
        let deleting = focused
            && self.popup.is_some()
            && ui.input(|i| i.key_pressed(Key::Backspace) || i.key_pressed(Key::Delete));
        let sig2 = (text_hash, caret_b);
        if focused && (explicit || ((typed || deleting || self.popup.is_some()) && sig2 != self.popup_sig)) {
            let keep_explicit = explicit || self.popup.as_ref().is_some_and(|p| p.explicit);
            let prev_label = self
                .popup
                .as_ref()
                .and_then(|p| p.items.get(p.selected))
                .map(|i| i.label.clone());
            let req = Request {
                text: &self.text,
                caret: caret_b,
                explicit: keep_explicit,
                dialect: self.dialect,
            };
            self.popup = complete(index, &req).map(|c| {
                let selected = prev_label
                    .and_then(|l| c.items.iter().position(|i| i.label == l))
                    .unwrap_or(0);
                Popup {
                    items: c.items,
                    selected,
                    replace: c.replace,
                    explicit: keep_explicit,
                    scroll_selected: true,
                }
            });
            self.popup_sig = sig2;
        }
        if self.popup.is_some() {
            let caret_rect = te
                .galley
                .pos_from_cursor(CCursor::new(sel_c))
                .translate(te.galley_pos.to_vec2());
            if let Some(idx) = self.show_popup(&ctx, &t, caret_rect, font_size)
                && self.accept(&ctx, idx)
            {
                out.changed = true;
            }
        }
        out
    }

    /// Paint the popup; returns the index of a clicked item.
    fn show_popup(&mut self, ctx: &egui::Context, t: &Theme, caret: Rect, font_size: f32) -> Option<usize> {
        let p = self.popup.as_mut()?;
        let font = theme::mono(font_size);
        let small = theme::mono((font_size - 2.0).max(8.0));
        let row_h = (font_size * 1.6).round();
        let width = 460.0;
        let visible = p.items.len().min(12);
        let height = visible as f32 * row_h + 26.0;
        let screen = ctx.content_rect();
        let mut pos = pos2(caret.left() - 30.0, caret.bottom() + 3.0);
        if pos.y + height > screen.bottom() {
            pos.y = caret.top() - height - 3.0;
        }
        pos.x = pos.x.min(screen.right() - width - 4.0).max(screen.left() + 4.0);
        let mut clicked = None;
        let selected = p.selected;
        let scroll_sel = std::mem::take(&mut p.scroll_selected);
        egui::Area::new(self.id.with("completion"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .interactable(true)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(t.panel)
                    .stroke(Stroke::new(1.0, t.accent.gamma_multiply(0.8)))
                    .corner_radius(CornerRadius::same(2))
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin::same(2));
                frame.show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    egui::ScrollArea::vertical()
                        .max_height(visible as f32 * row_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (i, it) in p.items.iter().enumerate() {
                                let (rect, resp) = ui.allocate_exact_size(vec2(width - 6.0, row_h), Sense::click());
                                let pa = ui.painter();
                                if i == selected {
                                    pa.rect_filled(rect, CornerRadius::ZERO, t.selection);
                                    pa.line_segment([rect.left_top(), rect.left_bottom()], Stroke::new(2.0, t.accent2));
                                    if scroll_sel {
                                        ui.scroll_to_rect(rect, None);
                                    }
                                } else if resp.hovered() {
                                    pa.rect_filled(rect, CornerRadius::ZERO, t.row_hover);
                                }
                                let (badge, color) = badge(t, it.kind);
                                let b = Rect::from_min_size(
                                    pos2(rect.left() + 6.0, rect.center().y - row_h * 0.32),
                                    vec2(row_h * 0.9, row_h * 0.64),
                                );
                                pa.rect_stroke(
                                    b,
                                    CornerRadius::same(2),
                                    Stroke::new(1.0, color),
                                    egui::StrokeKind::Inside,
                                );
                                pa.text(b.center(), Align2::CENTER_CENTER, badge, small.clone(), color);
                                let label_rect = pa.text(
                                    pos2(b.right() + 8.0, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    &it.label,
                                    font.clone(),
                                    t.text,
                                );
                                let detail_clip = pa.with_clip_rect(Rect::from_min_max(
                                    pos2(label_rect.right() + 12.0, rect.top()),
                                    pos2(rect.right() - 6.0, rect.bottom()),
                                ));
                                detail_clip.text(
                                    pos2(rect.right() - 6.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    &it.detail,
                                    small.clone(),
                                    t.text_faint,
                                );
                                if resp.clicked() {
                                    clicked = Some(i);
                                }
                            }
                        });
                    let n = p.items.len();
                    ui.label(
                        egui::RichText::new(format!(
                            "{n} match{} · ↑↓ · Enter/Tab accept · Esc",
                            if n == 1 { "" } else { "es" }
                        ))
                        .font(small.clone())
                        .color(t.text_faint),
                    );
                });
            });
        clicked
    }
}

/// Selection rectangles (galley coordinates) from the anchor to a caret point that may be
/// mid-animation: both points are row-centre positions; rows between them are filled whole,
/// like egui's own selection (half a row of width shows a selected newline).
pub(crate) fn selection_rects(galley: &Galley, anchor: Pos2, head: Pos2) -> Vec<Rect> {
    let row_at = |y: f32| {
        galley
            .rows
            .iter()
            .position(|r| y < r.rect().bottom())
            .unwrap_or(galley.rows.len().saturating_sub(1))
    };
    let a = (row_at(anchor.y), anchor.x);
    let h = (row_at(head.y), head.x);
    let (start, end) = if (a.0, a.1) <= (h.0, h.1) { (a, h) } else { (h, a) };
    let mut out = Vec::new();
    for ri in start.0..=end.0 {
        let Some(row) = galley.rows.get(ri) else { break };
        let r = row.rect();
        let left = if ri == start.0 { start.1 } else { r.left() };
        let right = if ri == end.0 {
            end.1
        } else if row.ends_with_newline {
            r.right() + r.height() * 0.5
        } else {
            r.right()
        };
        if right > left {
            out.push(Rect::from_x_y_ranges(left..=right, r.y_range()));
        }
    }
    out
}

fn badge(t: &Theme, k: ItemKind) -> (&'static str, Color32) {
    match k {
        ItemKind::Column => ("C", t.accent),
        ItemKind::Table => ("T", t.accent2),
        ItemKind::View => ("V", t.accent2),
        ItemKind::Alias => ("A", t.text_dim),
        ItemKind::Schema => ("S", t.warn),
        ItemKind::Database => ("D", t.warn),
        ItemKind::Procedure => ("P", t.warn),
        ItemKind::Function => ("ƒ", t.syntax.function),
        ItemKind::Keyword => ("K", t.syntax.keyword),
        ItemKind::Type => ("τ", t.syntax.type_),
        ItemKind::Variable => ("@", t.syntax.variable),
        ItemKind::Pragma => ("π", t.warn),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::THEMES;

    #[test]
    fn layout_job_covers_text_exactly_once() {
        let t = THEMES[0];
        let font = FontId::monospace(13.0);
        for src in [
            "select * from t where a = 'x' -- c",
            "",
            "é ü [x] @v 1.5",
            "select 'unterminated",
        ] {
            let job = layout_job(src, Dialect::MsSql, &t, &font);
            assert_eq!(job.text, src);
            let covered: usize = job
                .sections
                .iter()
                .map(|s| {
                    let (a, b): (usize, usize) = (s.byte_range.start.into(), s.byte_range.end.into());
                    b - a
                })
                .sum();
            assert_eq!(covered, src.len());
        }
    }

    #[test]
    fn keywords_and_strings_get_their_colours() {
        let t = THEMES[0];
        let job = layout_job("SELECT 'a'", Dialect::Sqlite, &t, &FontId::monospace(13.0));
        let colour_at = |b: usize| {
            job.sections
                .iter()
                .find(|s| {
                    let (lo, hi): (usize, usize) = (s.byte_range.start.into(), s.byte_range.end.into());
                    lo <= b && b < hi
                })
                .map(|s| s.format.color)
        };
        assert_eq!(colour_at(0), Some(t.syntax.keyword));
        assert_eq!(colour_at(8), Some(t.syntax.string));
    }
}
