//! DBlazar desktop app: a fast SQL IDE for SQL Server, PostgreSQL and SQLite.
//!
//!   dblazar [file.sql …]

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use dblazar_db::{MemorySecrets, OsKeyring, SecretStore};
use dblazar_ui::{AppPaths, DBlazarApp};

/// The app icon (assets/make_icon.py draws it; build.rs also embeds the .ico in the exe).
const ICON_PNG: &[u8] = include_bytes!("../assets/dblazar-256.png");

fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(ICON_PNG).unwrap_or_else(|e| {
        log::warn!("app icon: {e}");
        egui::IconData::default()
    })
}

/// Write panics to `crash.log` next to the settings (the window may have no console).
fn install_crash_log(dir: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = std::fs::create_dir_all(&dir);
        let msg = format!(
            "{}\n{info}\n{}\n\n",
            chrono_like_now(),
            std::backtrace::Backtrace::force_capture()
        );
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("crash.log"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, msg.as_bytes()));
        default(info);
    }));
}

fn chrono_like_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("[unix {secs}]")
}

/// Graphics setup, applied before wgpu touches any driver (approach taken from gridcraft's
/// `graphics.rs`, where it is documented in detail):
/// - Windows: DirectX 12 only. eframe's default also initialises Vulkan, and *enumerating*
///   Vulkan adapters crashes inside Intel's `igvk64.dll` on some UHD Graphics drivers — an
///   access violation in the driver that no Rust error handling can catch (seen on this
///   project's dev laptop too). `WGPU_BACKEND` still overrides.
/// - DirectX 12 shaders compile with FXC (`d3dcompiler_47.dll`, part of Windows), not whatever
///   `dxcompiler.dll` happens to be on the DLL path. `WGPU_DX12_COMPILER` overrides.
/// - Prefer the integrated GPU: an editor doesn't need the discrete one (less power, less
///   driver memory). `WGPU_POWER_PREF` overrides.
fn configure_graphics(options: &mut eframe::NativeOptions) {
    use eframe::egui_wgpu::WgpuSetup;
    use eframe::wgpu::{Backends, Dx12Compiler, PowerPreference};
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        if cfg!(windows) {
            create.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::DX12);
            create.instance_descriptor.backend_options.dx12.shader_compiler =
                Dx12Compiler::from_env().unwrap_or(Dx12Compiler::Fxc);
        }
        create.power_preference = PowerPreference::from_env().unwrap_or(PowerPreference::LowPower);
    }
}

fn main() -> eframe::Result<()> {
    let data_dir = dblazar_db::data_dir();
    dblazar_db::legacy::import_data(&data_dir);
    install_crash_log(data_dir.clone());
    let files: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("DBlazar")
            .with_app_id("dblazar")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([900.0, 560.0])
            .with_icon(icon())
            .with_drag_and_drop(true),
        persist_window: true,
        ..Default::default()
    };
    let mut options = options;
    configure_graphics(&mut options);
    eframe::run_native(
        "DBlazar",
        options,
        Box::new(move |cc| {
            // Passwords go to the OS credential store; fall back to memory if it is unavailable.
            let secrets: Box<dyn SecretStore> = match OsKeyring.get(&uuid::Uuid::nil()) {
                Ok(_) => Box::new(OsKeyring),
                Err(e) => {
                    log::warn!("credential store unavailable ({e}); passwords will not be remembered");
                    Box::new(MemorySecrets::default())
                }
            };
            let mut app = DBlazarApp::new(&cc.egui_ctx, AppPaths { data_dir }, secrets);
            if !files.is_empty() {
                app.open_files(&files);
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_decodes_with_transparent_cut_corner() {
        let i = super::icon();
        assert_eq!((i.width, i.height), (256, 256));
        assert_eq!(i.rgba.len(), 256 * 256 * 4);
        assert_eq!(i.rgba[3], 0, "top-left corner is cut away");
        let mid = ((128 * 256 + 128) * 4) as usize;
        assert_eq!(i.rgba[mid + 3], 255, "opaque centre");
    }
}
