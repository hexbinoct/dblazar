//! Fonts: the system's best faces when present, egui's bundled ones otherwise.
//!
//! - HUD / headings: Bahnschrift (DIN-style, ships with Windows) — the cyberpunk feel.
//! - UI text: Segoe UI; on Linux Inter, or the desktop's own face.
//! - Code and grid: Cascadia Mono, then Consolas; on Linux also JetBrains Mono, DejaVu Sans
//!   Mono, …; then egui's Hack.
//!
//! No font file is stored in this repository. Every system file is parsed first: egui
//! panics on a font it can't read, so a broken file is skipped, never handed over.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

use crate::theme::{HUD_FAMILY, MONO_FAMILY, UI_FAMILY};

/// Candidate files per family, best first.
struct Faces {
    ui: &'static [&'static str],
    hud: &'static [&'static str],
    mono: &'static [&'static str],
    /// Symbols the UI draws (▶ ■ ✕ ⟳ …) when the main face lacks them.
    symbols: &'static [&'static str],
}

const FACES: Faces = if cfg!(windows) {
    Faces {
        ui: &["segoeui.ttf"],
        hud: &["bahnschrift.ttf", "segoeui.ttf"],
        mono: &["CascadiaMono.ttf", "CascadiaMono-Regular.ttf", "consola.ttf"],
        symbols: &["seguisym.ttf"],
    }
} else {
    // File names as Debian/Ubuntu, Fedora and Arch package them.
    Faces {
        ui: LINUX_UI,
        hud: LINUX_UI,
        mono: &[
            "CascadiaMono.ttf",
            "CascadiaMono-Regular.ttf",
            "CascadiaMono-Regular.otf",
            "JetBrainsMono-Regular.ttf",
            "JetBrainsMono-Regular.otf",
            "JetBrainsMono[wght].ttf",
            "AdwaitaMono-Regular.ttf",
            "NotoSansMono-Regular.ttf",
            "NotoSansMono[wght].ttf",
            "DejaVuSansMono.ttf",
            "LiberationMono-Regular.ttf",
        ],
        symbols: &["DejaVuSans.ttf", "NotoSansSymbols2-Regular.ttf"],
    }
};

const LINUX_UI: &[&str] = &[
    "Inter-Regular.otf",
    "Inter-Regular.ttf",
    "InterVariable.ttf",
    "AdwaitaSans-Regular.ttf",
    "NotoSans-Regular.ttf",
    "NotoSans[wght].ttf",
    "Ubuntu[wdth,wght].ttf",
    "Ubuntu-R.ttf",
    "Cantarell-VF.otf",
    "DejaVuSans.ttf",
    "LiberationSans-Regular.ttf",
];

/// Folders holding fonts, most specific first. Linux keeps them in nested folders.
fn font_dirs() -> Vec<PathBuf> {
    if cfg!(windows) {
        return vec![PathBuf::from("C:\\Windows\\Fonts")];
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let home = var("HOME").map(PathBuf::from);
    let user_data = var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let shared = var("XDG_DATA_DIRS").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = user_data.into_iter().map(|d| d.join("fonts")).collect();
    dirs.extend(home.map(|h| h.join(".fonts")));
    dirs.extend(std::env::split_paths(&shared).map(|d| d.join("fonts")));
    dirs.extend(["/usr/local/share/fonts", "/usr/share/fonts"].map(PathBuf::from));
    dirs
}

/// Where each wanted file is; a file in an earlier folder wins.
fn find_files(dirs: &[PathBuf], wanted: &[&str]) -> HashMap<String, PathBuf> {
    /// Deep enough for `truetype/<family>/<file>`; also ends symlink loops.
    const MAX_DEPTH: usize = 6;
    fn walk(dir: &Path, depth: usize, wanted: &[&str], found: &mut HashMap<String, PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for path in entries.flatten().map(|e| e.path()) {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if wanted.contains(&name) {
                found.entry(name.to_string()).or_insert(path);
            } else if depth < MAX_DEPTH && path.extension().is_none_or(|e| e != "ttf" && e != "otf") && path.is_dir() {
                walk(&path, depth + 1, wanted, found);
            }
        }
    }
    let mut found = HashMap::new();
    if cfg!(windows) {
        // One flat folder: look the files up directly.
        for (dir, name) in dirs.iter().flat_map(|d| wanted.iter().map(move |n| (d, n))) {
            found.entry(name.to_string()).or_insert_with(|| dir.join(name));
        }
    } else {
        for dir in dirs {
            walk(dir, 0, wanted, &mut found);
        }
    }
    found
}

fn parses(bytes: &[u8]) -> bool {
    use skrifa::MetadataProvider;
    skrifa::FontRef::from_index(bytes, 0).is_ok_and(|f| f.charmap().has_map())
}

/// Load the first candidate file that exists and parses.
fn load_first(files: &HashMap<String, PathBuf>, candidates: &[&str]) -> Option<(String, Vec<u8>)> {
    for name in candidates {
        let Some(path) = files.get(*name) else { continue };
        if let Ok(bytes) = std::fs::read(path) {
            if parses(&bytes) {
                return Some((name.to_string(), bytes));
            }
            log::warn!("skipping unreadable font {}", path.display());
        }
    }
    None
}

/// Build the font definitions (pure apart from reading the system font directories).
pub fn definitions() -> FontDefinitions {
    let wanted = [FACES.ui, FACES.hud, FACES.mono, FACES.symbols].concat();
    let files = find_files(&font_dirs(), &wanted);
    let mut defs = FontDefinitions::default();
    // egui's bundled faces stay as fallbacks (they also carry the symbols/emoji we draw).
    let proportional = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let monospace = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();

    let mut family = |key: &str, candidates: &[&str], fallbacks: &[String]| {
        let mut list = Vec::new();
        if let Some((name, bytes)) = load_first(&files, candidates) {
            defs.font_data
                .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
            list.push(name);
        }
        list.extend(fallbacks.iter().cloned());
        defs.families.insert(FontFamily::Name(key.into()), list);
    };
    family(UI_FAMILY, FACES.ui, &proportional);
    family(HUD_FAMILY, FACES.hud, &proportional);
    family(MONO_FAMILY, FACES.mono, &monospace);
    if let Some((name, bytes)) = load_first(&files, FACES.symbols) {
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
    #[cfg(not(windows))]
    fn finds_nested_files_and_prefers_the_first_folder() {
        let root = std::env::temp_dir().join(format!("dblazar-fonts-{}", uuid::Uuid::new_v4()));
        let (user, system) = (root.join("user"), root.join("system"));
        for f in [
            user.join("a.ttf"),
            system.join("truetype/x/a.ttf"),
            system.join("truetype/x/b.otf"),
        ] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "x").unwrap();
        }
        let found = find_files(
            &[user.clone(), root.join("missing"), system.clone()],
            &["a.ttf", "b.otf", "c.ttf"],
        );
        assert_eq!(found.get("a.ttf"), Some(&user.join("a.ttf")));
        assert_eq!(found.get("b.otf"), Some(&system.join("truetype/x/b.otf")));
        assert_eq!(found.len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(!parses(b"not a font"));
        assert!(!parses(&[]));
    }
}
