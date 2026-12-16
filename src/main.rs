// Sin ventana de consola en las compilaciones release de Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ai;
mod app;
mod complete;
mod config;
mod db;
mod editor;
mod export;
mod grid;
mod highlight;
mod sqlgen;
mod sqlsplit;
mod recycle;
mod tns;
mod viewers;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Queries")
            .with_app_id("queries")
            .with_icon(std::sync::Arc::new(egui::IconData {
                rgba: include_bytes!("../assets/icon64.rgba").to_vec(),
                width: 64,
                height: 64,
            }))
            .with_inner_size([1400.0, 900.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Queries",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}

/// El mingw-w64 de 32 bits de Homebrew usa excepciones SJLJ, pero la
/// biblioteca estándar de Rust para i686-pc-windows-gnu espera DWARF.
/// Con `panic = "abort"` nunca se desenrolla la pila, así que basta con abortar.
#[cfg(all(target_os = "windows", target_env = "gnu", target_arch = "x86"))]
#[no_mangle]
pub extern "C" fn _Unwind_Resume() -> ! {
    std::process::abort()
}

#[cfg(test)]
mod glyph_tests {
    /// Todos los símbolos usados en la interfaz deben existir en las fuentes de egui
    /// (si no, se ven como un cuadrado).
    #[test]
    fn all_ui_symbols_have_glyphs() {
        let ctx = eframe::egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {});
        let srcs = [
            include_str!("app.rs"),
            include_str!("grid.rs"),
            include_str!("editor.rs"),
            include_str!("viewers.rs"),
        ];
        let mut missing = std::collections::BTreeSet::new();
        for s in srcs {
            for c in s.chars() {
                if (c as u32) < 0x2000 {
                    continue;
                }
                let ok = ctx.fonts(|f| f.has_glyph(&eframe::egui::FontId::proportional(14.0), c));
                if !ok {
                    missing.insert(format!("{c} U+{:04X}", c as u32));
                }
            }
        }
        assert!(missing.is_empty(), "sin glifo: {missing:?}");
    }
}
