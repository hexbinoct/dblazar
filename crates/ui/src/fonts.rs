//! Fonts: the system's best faces when present, egui's bundled ones otherwise.
//!
//! - HUD / headings: Bahnschrift (DIN-style, ships with Windows) — the cyberpunk feel.
//! - UI text: Segoe UI.
//! - Code and grid: Cascadia Mono, then Consolas, then egui's Hack.
//!
//! No font file is stored in this repository. Every system file is parsed first: egui
//! panics on a font it can't read, so a broken file is skipped, never handed over.

use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

use crate::theme::{HUD_FAMILY, MONO_FAMILY, UI_FAMILY};

#[cfg(windows)]
const FONT_DIR: &str = "C:\\Windows\\Fonts";

fn parses(bytes: &[u8]) -> bool {
    use skrifa::MetadataProvider;
    skrifa::FontRef::from_index(bytes, 0).is_ok_and(|f| f.charmap().has_map())
}

/// Load the first candidate file that exists and parses.
fn load_first(candidates: &[&str]) -> Option<(String, Vec<u8>)> {
    #[cfg(windows)]
    for name in candidates {
        let path = std::path::Path::new(FONT_DIR).join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            if parses(&bytes) {
                return Some((name.to_string(), bytes));
            }
            log::warn!("skipping unreadable font {}", path.display());
        }
    }
    #[cfg(not(windows))]
    let _ = candidates;
    None
}

/// Build the font definitions (pure apart from reading the system font directory).
pub fn definitions() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    // egui's bundled faces stay as fallbacks (they also carry the symbols/emoji we draw).
    let proportional = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let monospace = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();

    let mut family = |key: &str, files: &[&str], fallbacks: &[String]| {
        let mut list = Vec::new();
        if let Some((name, bytes)) = load_first(files) {
            defs.font_data
                .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
            list.push(name);
        }
        list.extend(fallbacks.iter().cloned());
        defs.families.insert(FontFamily::Name(key.into()), list);
    };
    family(UI_FAMILY, &["segoeui.ttf"], &proportional);
    family(HUD_FAMILY, &["bahnschrift.ttf", "segoeui.ttf"], &proportional);
    family(
        MONO_FAMILY,
        &["CascadiaMono.ttf", "CascadiaMono-Regular.ttf", "consola.ttf"],
        &monospace,
    );
    // Symbols used by the UI (▶ ■ ✕ ⟳ …) when the main face lacks them.
    if let Some((name, bytes)) = load_first(&["seguisym.ttf"]) {
        defs.font_data
            .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
        for key in [UI_FAMILY, HUD_FAMILY, MONO_FAMILY] {
            if let Some(list) = defs.families.get_mut(&FontFamily::Name(key.into())) {
                list.push(name.clone());
            }
        }
    }
    defs
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_always_exist_with_fallbacks() {
        let defs = definitions();
        for key in [UI_FAMILY, HUD_FAMILY, MONO_FAMILY] {
            let list = defs.families.get(&FontFamily::Name(key.into()));
            assert!(list.is_some_and(|l| !l.is_empty()), "{key}");
            for name in list.into_iter().flatten() {
                assert!(defs.font_data.contains_key(name), "{key} → {name} has data");
            }
        }
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(!parses(b"not a font"));
        assert!(!parses(&[]));
    }
}
