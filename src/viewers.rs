//! Ventanas flotantes: ficha de una tabla/vista y visor de contenidos largos
//! (CLOB, BLOB, textos grandes) con apertura en un programa externo.

use crate::db::TableInfo;
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;

/// Lo que piden las ventanas a la aplicación.
pub enum ViewerAct {
    SelectAll(String),
    Ddl(String, String, String),
    Toast(String, bool),
}

// ------------------------------------------------------------------ ficha

pub struct TableWin {
    pub id: u64,
    pub env: u64,
    pub info: TableInfo,
    pub open: bool,
}

fn as_text(t: &TableInfo) -> String {
    let mut s = format!("{} {}.{}\n", t.kind, t.owner, t.name);
    if !t.comment.is_empty() {
        s.push_str(&format!("-- {}\n", t.comment));
    }
    s.push_str("\nCOLUMNAS\n");
    for c in &t.columns {
        s.push_str(&format!(
            "  {}{} {}{}{}{}\n",
            if c.pk { "[PK] " } else { "" },
            c.name,
            c.data_type,
            if c.nullable { "" } else { " NOT NULL" },
            c.default.as_ref().map(|d| format!(" DEFAULT {d}")).unwrap_or_default(),
            if c.comment.is_empty() { String::new() } else { format!("  -- {}", c.comment) }
        ));
    }
    if !t.constraints.is_empty() {
        s.push_str("\nRESTRICCIONES\n");
        for c in &t.constraints {
            s.push_str(&format!("  {} ({}): ({}) {}\n", c.name, c.kind, c.columns.join(", "), c.detail));
        }
    }
    if !t.referenced_by.is_empty() {
        s.push_str("\nREFERENCIADA POR\n");
        for (cn, tb, cols) in &t.referenced_by {
            s.push_str(&format!("  {tb}({}) [{cn}]\n", cols.join(", ")));
        }
    }
    if !t.indexes.is_empty() {
        s.push_str("\nÍNDICES\n");
        for i in &t.indexes {
            s.push_str(&format!("  {}{} ({}) {}\n", i.name, if i.unique { " UNIQUE" } else { "" }, i.columns.join(", "), i.kind));
        }
    }
    if !t.triggers.is_empty() {
        s.push_str("\nTRIGGERS\n");
        for (n, e, st) in &t.triggers {
            s.push_str(&format!("  {n} ({e}) {st}\n"));
        }
    }
    s
}

pub fn table_window(ctx: &egui::Context, w: &mut TableWin, acts: &mut Vec<ViewerAct>) {
    let t = &w.info;
    let full = format!("{}.{}", t.owner, t.name);
    let pk_color = Color32::from_rgb(0xe0, 0x9b, 0x2d);
    egui::Window::new(format!("{} {}", t.kind.to_lowercase(), full))
        .id(egui::Id::new(("table-win", w.id)))
        .open(&mut w.open)
        .default_size([760.0, 520.0])
        .resizable(true)
        .vscroll(true)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Ver datos").on_hover_text("SELECT * en una pestaña nueva").clicked() {
                    acts.push(ViewerAct::SelectAll(full.clone()));
                }
                if ui.button("Ver DDL").clicked() {
                    acts.push(ViewerAct::Ddl(t.owner.clone(), t.name.clone(), t.kind.clone()));
                }
                if ui.button("Copiar como texto").clicked() {
                    ui.ctx().copy_text(as_text(t));
                    acts.push(ViewerAct::Toast("Definición copiada".into(), false));
                }
                if let Some(n) = t.num_rows {
                    ui.label(RichText::new(format!(
                        "≈ {n} filas{}",
                        t.last_analyzed.as_ref().map(|d| format!(" (estadísticas del {d})")).unwrap_or_default()
                    )).small().weak());
                }
            });
            if !t.comment.is_empty() {
                ui.label(RichText::new(&t.comment).italics());
            }
            ui.separator();
            egui::CollapsingHeader::new(RichText::new(format!("Columnas ({})", t.columns.len())).strong())
                .default_open(true)
                .show(ui, |ui| {
                    egui::Grid::new(("cols", w.id)).striped(true).num_columns(5).spacing([12.0, 3.0]).show(ui, |ui| {
                        for h in ["Columna", "Tipo", "Nulo", "Por defecto", "Comentario"] {
                            ui.label(RichText::new(h).small().weak());
                        }
                        ui.end_row();
                        for c in &t.columns {
                            let mut name = RichText::new(format!("{}{}", if c.pk { "🔑 " } else { "" }, c.name)).monospace();
                            if c.pk {
                                name = name.color(pk_color).strong();
                            }
                            ui.label(name);
                            ui.label(RichText::new(&c.data_type).monospace());
                            ui.label(if c.nullable { "sí" } else { "NOT NULL" });
                            ui.label(RichText::new(c.default.clone().unwrap_or_default()).monospace().small());
                            ui.label(RichText::new(&c.comment).small());
                            ui.end_row();
                        }
                    });
                });
            egui::CollapsingHeader::new(RichText::new(format!("Claves y restricciones ({})", t.constraints.len())).strong())
                .default_open(true)
                .show(ui, |ui| {
                    if t.constraints.is_empty() {
                        ui.label(RichText::new("Ninguna").weak());
                    }
                    egui::Grid::new(("cons", w.id)).striped(true).num_columns(4).spacing([12.0, 3.0]).show(ui, |ui| {
                        for c in &t.constraints {
                            ui.label(RichText::new(&c.kind).strong());
                            ui.label(RichText::new(&c.name).monospace().small());
                            ui.label(RichText::new(c.columns.join(", ")).monospace());
                            let mut d = c.detail.clone();
                            if c.kind.starts_with("Clave ajena") {
                                d = format!("➡ {d}");
                            }
                            if !c.enabled {
                                d.push_str("  (deshabilitada)");
                            }
                            ui.label(RichText::new(d).monospace().small());
                            ui.end_row();
                        }
                    });
                });
            if !t.referenced_by.is_empty() {
                egui::CollapsingHeader::new(RichText::new(format!("Referenciada por ({})", t.referenced_by.len())).strong())
                    .default_open(true)
                    .show(ui, |ui| {
                        egui::Grid::new(("refs", w.id)).striped(true).num_columns(2).spacing([12.0, 3.0]).show(ui, |ui| {
                            for (cn, tb, cols) in &t.referenced_by {
                                ui.label(RichText::new(format!("{tb}({})", cols.join(", "))).monospace());
                                ui.label(RichText::new(cn).monospace().small().weak());
                                ui.end_row();
                            }
                        });
                    });
            }
            egui::CollapsingHeader::new(RichText::new(format!("Índices ({})", t.indexes.len())).strong())
                .default_open(true)
                .show(ui, |ui| {
                    if t.indexes.is_empty() {
                        ui.label(RichText::new("Ninguno").weak());
                    }
                    egui::Grid::new(("idx", w.id)).striped(true).num_columns(4).spacing([12.0, 3.0]).show(ui, |ui| {
                        for i in &t.indexes {
                            ui.label(RichText::new(&i.name).monospace());
                            ui.label(if i.unique { RichText::new("UNIQUE").strong() } else { RichText::new("") });
                            ui.label(RichText::new(i.columns.join(", ")).monospace());
                            ui.label(RichText::new(i.kind.to_lowercase()).small().weak());
                            ui.end_row();
                        }
                    });
                });
            if !t.triggers.is_empty() {
                egui::CollapsingHeader::new(RichText::new(format!("Triggers ({})", t.triggers.len())).strong()).show(ui, |ui| {
                    for (n, e, st) in &t.triggers {
                        ui.label(RichText::new(format!("{n}  ·  {e}  ·  {st}")).monospace());
                    }
                });
            }
            if let Some(v) = &t.view_text {
                egui::CollapsingHeader::new(RichText::new("Consulta de la vista").strong()).show(ui, |ui| {
                    let mut s = v.as_str();
                    ui.add(egui::TextEdit::multiline(&mut s).code_editor().desired_width(f32::INFINITY));
                });
            }
        });
}

// ------------------------------------------------------------------ visor

pub enum LobContent {
    Loading,
    Text(String),
    Bytes(Vec<u8>),
    Error(String),
}

pub struct LobWin {
    pub id: u64,
    pub title: String,
    /// (pestaña, resultado, fila, columna) que espera la respuesta
    pub key: (u64, u64, usize, usize),
    pub content: LobContent,
    pub wrap: bool,
    pub open: bool,
}

/// Tipo de fichero por su firma (para abrir los BLOB con el programa adecuado).
pub fn sniff(b: &[u8]) -> (&'static str, &'static str) {
    let starts = |p: &[u8]| b.starts_with(p);
    if starts(b"%PDF") {
        ("PDF", "pdf")
    } else if starts(&[0x89, b'P', b'N', b'G']) {
        ("imagen PNG", "png")
    } else if starts(&[0xFF, 0xD8, 0xFF]) {
        ("imagen JPEG", "jpg")
    } else if starts(b"GIF8") {
        ("imagen GIF", "gif")
    } else if starts(b"BM") {
        ("imagen BMP", "bmp")
    } else if starts(b"PK\x03\x04") {
        ("ZIP / Office (docx, xlsx…)", "zip")
    } else if starts(&[0xD0, 0xCF, 0x11, 0xE0]) {
        ("Office antiguo (doc, xls…)", "doc")
    } else if starts(&[0x1F, 0x8B]) {
        ("GZIP", "gz")
    } else if starts(b"<?xml") {
        ("XML", "xml")
    } else {
        ("binario", "bin")
    }
}

/// ¿Los bytes son texto legible?
pub fn bytes_as_text(b: &[u8]) -> Option<String> {
    if b.contains(&0) {
        return None;
    }
    match std::str::from_utf8(b) {
        Ok(s) => Some(s.to_string()),
        Err(_) => {
            let ctrl = b.iter().filter(|&&c| c < 0x09 || (0x0e..0x20).contains(&c)).count();
            (ctrl * 50 < b.len().max(1)).then(|| encoding_rs::WINDOWS_1252.decode_without_bom_handling(b).0.into_owned())
        }
    }
}

fn hex_dump(b: &[u8], max: usize) -> String {
    let mut s = String::new();
    for (i, chunk) in b.chunks(16).take(max / 16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|x| format!("{x:02X}")).collect();
        let asc: String = chunk.iter().map(|&x| if (0x20..0x7f).contains(&x) { x as char } else { '.' }).collect();
        s.push_str(&format!("{:08X}  {:<48}  {asc}\n", i * 16, hex.join(" ")));
    }
    if b.len() > max {
        s.push_str(&format!("… ({} bytes en total)\n", b.len()));
    }
    s
}

/// Formatea JSON si el texto lo es.
fn pretty_json(s: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(s.trim()).ok()?;
    serde_json::to_string_pretty(&v).ok()
}

fn temp_file(title: &str, ext: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("Queries");
    let _ = std::fs::create_dir_all(&dir);
    let safe: String = title.chars().map(|c| if c.is_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0) % 100_000;
    dir.join(format!("{safe}_{stamp}.{ext}"))
}

/// Abre un fichero: con el programa configurado (si es texto y hay uno)
/// o con el programa predeterminado del sistema.
pub fn open_external(path: &std::path::Path, program: &str, is_text: bool) -> Result<(), String> {
    let mut cmd = if is_text && !program.trim().is_empty() {
        let mut c = std::process::Command::new(program.trim());
        c.arg(path);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new(if is_text { "notepad.exe" } else { "explorer.exe" });
        c.arg(path);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        if is_text {
            c.arg("-t");
        }
        c.arg(path);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    cmd.spawn().map(|_| ()).map_err(|e| format!("No se pudo abrir el programa: {e}"))
}

pub fn lob_window(ctx: &egui::Context, w: &mut LobWin, program: &str, acts: &mut Vec<ViewerAct>) {
    let title = w.title.clone();
    let mut new_content: Option<LobContent> = None;
    egui::Window::new(&w.title)
        .id(egui::Id::new(("lob-win", w.id)))
        .open(&mut w.open)
        .default_size([720.0, 480.0])
        .resizable(true)
        .show(ctx, |ui| match &w.content {
            LobContent::Loading => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Leyendo el contenido de la base de datos…");
                });
            }
            LobContent::Error(e) => {
                ui.label(RichText::new(e).color(Color32::LIGHT_RED));
            }
            LobContent::Text(text) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{} caracteres · {} líneas", text.chars().count(), text.lines().count())).small().weak());
                    ui.separator();
                    if ui.button("Copiar todo").clicked() {
                        ui.ctx().copy_text(text.clone());
                        acts.push(ViewerAct::Toast("Contenido copiado al portapapeles".into(), false));
                    }
                    if ui.button("Guardar como…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_file_name(format!("{title}.txt")).save_file() {
                            if let Err(e) = std::fs::write(&p, text.as_bytes()) {
                                acts.push(ViewerAct::Toast(format!("No se pudo guardar: {e}"), true));
                            }
                        }
                    }
                    let ext = if pretty_json(text).is_some() { "json" } else if text.trim_start().starts_with('<') { "xml" } else { "txt" };
                    let prog_name = if program.trim().is_empty() { "el editor del sistema".to_string() } else { program_name(program) };
                    if ui.button(format!("Abrir en {prog_name}")).on_hover_text("Configurable en Ajustes ➡ Editor externo").clicked() {
                        let p = temp_file(&title, ext);
                        match std::fs::write(&p, text.as_bytes()) {
                            Ok(_) => {
                                if let Err(e) = open_external(&p, program, true) {
                                    acts.push(ViewerAct::Toast(e, true));
                                }
                            }
                            Err(e) => acts.push(ViewerAct::Toast(format!("No se pudo crear el fichero temporal: {e}"), true)),
                        }
                    }
                    if let Some(p) = pretty_json(text) {
                        if ui.button("Formatear JSON").clicked() {
                            new_content = Some(LobContent::Text(p));
                        }
                    }
                    ui.checkbox(&mut w.wrap, "Ajuste de línea");
                });
                ui.separator();
                let scroll = if w.wrap { egui::ScrollArea::vertical() } else { egui::ScrollArea::both() };
                scroll.auto_shrink([false, false]).show(ui, |ui| {
                    let mut s = text.as_str();
                    let mut te = egui::TextEdit::multiline(&mut s).code_editor().desired_width(if w.wrap { ui.available_width() } else { f32::INFINITY });
                    if !w.wrap {
                        te = te.desired_width(f32::INFINITY);
                    }
                    ui.add(te);
                });
            }
            LobContent::Bytes(b) => {
                let (kind, ext) = sniff(b);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{} bytes · {kind}", b.len())).strong());
                    ui.separator();
                    if ui.button("Guardar como…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_file_name(format!("{title}.{ext}")).save_file() {
                            if let Err(e) = std::fs::write(&p, b) {
                                acts.push(ViewerAct::Toast(format!("No se pudo guardar: {e}"), true));
                            }
                        }
                    }
                    if ui.button("Abrir con el programa predeterminado").clicked() {
                        let p = temp_file(&title, ext);
                        match std::fs::write(&p, b) {
                            Ok(_) => {
                                if let Err(e) = open_external(&p, "", false) {
                                    acts.push(ViewerAct::Toast(e, true));
                                }
                            }
                            Err(e) => acts.push(ViewerAct::Toast(format!("No se pudo crear el fichero temporal: {e}"), true)),
                        }
                    }
                    if ui.button("Ver como texto").clicked() {
                        new_content = Some(LobContent::Text(encoding_rs::WINDOWS_1252.decode_without_bom_handling(b).0.into_owned()));
                    }
                    if ui.button("Copiar en hexadecimal").clicked() {
                        ui.ctx().copy_text(b.iter().map(|x| format!("{x:02X}")).collect());
                    }
                });
                ui.separator();
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    let dump = hex_dump(b, 16 * 1024);
                    let mut s = dump.as_str();
                    ui.add(egui::TextEdit::multiline(&mut s).code_editor().desired_width(f32::INFINITY));
                });
            }
        });
    if let Some(c) = new_content {
        w.content = c;
    }
}

fn program_name(p: &str) -> String {
    std::path::Path::new(p.trim())
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_content() {
        assert_eq!(sniff(b"%PDF-1.4 ...").1, "pdf");
        assert_eq!(bytes_as_text("hola qué tal".as_bytes()).as_deref(), Some("hola qué tal"));
        assert!(bytes_as_text(&[0x89, b'P', b'N', b'G', 0, 1, 2]).is_none());
        assert!(pretty_json("{\"a\":1}").unwrap().contains("\n"));
        assert!(hex_dump(&[0x41, 0x42], 64).contains("41 42"));
    }
}
