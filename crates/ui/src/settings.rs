//! User settings (persisted to `settings.json`) and the settings window.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::theme::{self, DEFAULT_THEME, THEMES, Theme};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub ui_size: f32,
    pub editor_size: f32,
    pub grid_size: f32,
    /// Rows read per run before the result is cut off (the grid itself has no limit).
    pub max_rows: usize,
    /// Faint CRT scanlines over the background.
    pub scanlines: bool,
    /// The editor caret (and Shift-selection) glides to explicit moves instead of jumping.
    pub smooth_caret: bool,
    /// Reopen the tabs (and unsaved text) of the last session.
    pub restore_session: bool,
    pub sidebar: bool,
    pub recent_files: Vec<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: DEFAULT_THEME.into(),
            ui_size: 13.5,
            editor_size: 14.0,
            grid_size: 13.0,
            max_rows: 500_000,
            scanlines: true,
            smooth_caret: true,
            restore_session: true,
            sidebar: true,
            recent_files: Vec::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
            .unwrap_or_default()
            .sanitized()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        dblazar_db::profile::write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())
    }

    /// Clamp values a hand-edited file could break.
    pub fn sanitized(mut self) -> Settings {
        self.ui_size = self.ui_size.clamp(9.0, 24.0);
        self.editor_size = self.editor_size.clamp(9.0, 32.0);
        self.grid_size = self.grid_size.clamp(9.0, 28.0);
        self.max_rows = self.max_rows.clamp(100, 10_000_000);
        self.recent_files.truncate(12);
        self
    }

    pub fn push_recent(&mut self, p: &Path) {
        self.recent_files.retain(|x| x != p);
        self.recent_files.insert(0, p.to_path_buf());
        self.recent_files.truncate(12);
    }
}

/// The settings window. Returns true when something changed (caller applies + saves).
pub fn window(ctx: &egui::Context, open: &mut bool, s: &mut Settings) -> bool {
    let mut changed = false;
    let t = Theme::current(ctx);
    egui::Window::new("SETTINGS")
        .open(open)
        .resizable(false)
        .collapsible(false)
        .default_width(460.0)
        .show(ctx, |ui| {
            theme::hud_label(ui, &t, "Theme");
            egui::Grid::new("themes")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    for (i, th) in THEMES.iter().enumerate() {
                        let selected = s.theme == th.id;
                        let resp = ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(egui::vec2(46.0, 16.0), egui::Sense::hover());
                            let p = ui.painter();
                            p.rect_filled(r, egui::CornerRadius::same(2), th.surface);
                            for (k, c) in [th.accent, th.accent2, th.syntax.keyword, th.syntax.string]
                                .iter()
                                .enumerate()
                            {
                                let x = r.left() + 5.0 + k as f32 * 10.0;
                                p.rect_filled(
                                    egui::Rect::from_min_size(egui::pos2(x, r.top() + 4.0), egui::vec2(7.0, 8.0)),
                                    egui::CornerRadius::ZERO,
                                    *c,
                                );
                            }
                            p.rect_stroke(
                                r,
                                egui::CornerRadius::same(2),
                                egui::Stroke::new(1.0, if selected { t.accent } else { t.border }),
                                egui::StrokeKind::Inside,
                            );
                            ui.radio(selected, th.name)
                        });
                        if resp.inner.clicked() {
                            s.theme = th.id.into();
                            changed = true;
                        }
                        if i % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(8.0);
            theme::hud_label(ui, &t, "Fonts");
            egui::Grid::new("sizes")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Interface");
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.ui_size, 10.0..=20.0)
                                .step_by(0.5)
                                .suffix(" px"),
                        )
                        .changed();
                    ui.end_row();
                    ui.label("Editor");
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.editor_size, 10.0..=26.0)
                                .step_by(0.5)
                                .suffix(" px"),
                        )
                        .changed();
                    ui.end_row();
                    ui.label("Result grid");
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut s.grid_size, 10.0..=22.0)
                                .step_by(0.5)
                                .suffix(" px"),
                        )
                        .changed();
                    ui.end_row();
                });
            ui.add_space(8.0);
            theme::hud_label(ui, &t, "Results");
            ui.horizontal(|ui| {
                ui.label("Max rows per run");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut s.max_rows)
                            .range(100..=10_000_000)
                            .speed(1000),
                    )
                    .changed();
            });
            ui.label(
                egui::RichText::new("The grid scrolls any number of rows smoothly; this caps memory per result.")
                    .small()
                    .color(t.text_faint),
            );
            ui.add_space(8.0);
            theme::hud_label(ui, &t, "Behaviour");
            changed |= ui.checkbox(&mut s.scanlines, "CRT scanlines").changed();
            changed |= ui.checkbox(&mut s.smooth_caret, "Smooth caret movement").changed();
            changed |= ui
                .checkbox(&mut s.restore_session, "Reopen tabs and unsaved text on start")
                .changed();
            changed |= ui.checkbox(&mut s.sidebar, "Show schema sidebar (Ctrl+B)").changed();
        });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_sanitize() {
        let dir = std::env::temp_dir().join(format!("dblazar-settings-{}", uuid::Uuid::new_v4()));
        let p = dir.join("settings.json");
        let mut s = Settings {
            theme: "matrix".into(),
            max_rows: 1234,
            ..Default::default()
        };
        s.push_recent(Path::new("a.sql"));
        s.push_recent(Path::new("b.sql"));
        s.push_recent(Path::new("a.sql"));
        assert_eq!(s.recent_files, vec![PathBuf::from("a.sql"), PathBuf::from("b.sql")]);
        assert!(s.save(&p).is_ok());
        assert_eq!(Settings::load(&p), s);
        std::fs::write(&p, r#"{"editor_size": 999, "max_rows": 1}"#).ok();
        let l = Settings::load(&p);
        assert_eq!(
            (l.editor_size, l.max_rows, l.theme.as_str()),
            (32.0, 100, DEFAULT_THEME)
        );
        assert!(l.smooth_caret, "an older settings file gets smooth caret on");
        std::fs::write(&p, r#"{"smooth_caret": false}"#).ok();
        assert!(!Settings::load(&p).smooth_caret);
        assert_eq!(Settings::load(&dir.join("missing.json")), Settings::default());
        let _ = std::fs::remove_dir_all(dir);
    }
}
