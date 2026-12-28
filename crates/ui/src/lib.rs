//! DBlazar UI (egui): theme, editor with completion, virtualised result grid, tabs,
//! connection manager and the application shell.

pub mod app;
pub mod backup;
pub mod caret_anim;
pub mod connections;
pub mod edit_ops;
pub mod editor;
pub mod files;
pub mod fonts;
pub mod grid;
pub mod settings;
pub mod sidebar;
pub mod tabs;
pub mod theme;

pub use app::{AppPaths, DBlazarApp};
