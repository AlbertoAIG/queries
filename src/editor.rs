//! Pestaña de editor SQL: texto, resaltado cacheado, números de línea,
//! buscar/reemplazar y lectura/escritura de ficheros (UTF-8 o Windows-1252).

use crate::complete::{self, Item, Kind, Meta, Need};
use crate::grid::ResultView;
use crate::highlight;
use crate::sqlsplit;
use eframe::egui::{self, text::CCursor, text::CCursorRange, Galley, Key, KeyboardShortcut, Modifiers, RichText, Sense};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Enc {
    Utf8,
    Utf8Bom,
    Cp1252,
    Latin9,
    Utf16Le,
    Utf16Be,
}

impl Enc {
    pub const ALL: [Enc; 6] = [Enc::Utf8, Enc::Utf8Bom, Enc::Cp1252, Enc::Latin9, Enc::Utf16Le, Enc::Utf16Be];
    pub fn label(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf8Bom => "UTF-8 con BOM",
            Enc::Cp1252 => "Windows-1252 (ANSI)",
            Enc::Latin9 => "ISO-8859-15",
            Enc::Utf16Le => "UTF-16 LE",
            Enc::Utf16Be => "UTF-16 BE",
        }
    }
}

/// Decodifica bytes con una codificación concreta.
pub fn decode_as(bytes: &[u8], enc: Enc) -> String {
    let strip = |b: &'static [u8]| bytes.strip_prefix(b).unwrap_or(bytes);
    match enc {
        Enc::Utf8 | Enc::Utf8Bom => String::from_utf8_lossy(strip(&[0xEF, 0xBB, 0xBF])).into_owned(),
        Enc::Cp1252 => encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned(),
        Enc::Latin9 => encoding_rs::ISO_8859_15.decode_without_bom_handling(bytes).0.into_owned(),
        Enc::Utf16Le => encoding_rs::UTF_16LE.decode_without_bom_handling(strip(&[0xFF, 0xFE])).0.into_owned(),
        Enc::Utf16Be => encoding_rs::UTF_16BE.decode_without_bom_handling(strip(&[0xFE, 0xFF])).0.into_owned(),
    }
}

/// UTF-8 "tolerante": las secuencias UTF-8 válidas se leen como UTF-8 y los
/// bytes sueltos como Windows-1252 (ficheros con codificación mezclada).
fn decode_mixed(bytes: &[u8]) -> (String, usize) {
    let mut out = String::with_capacity(bytes.len());
    let mut multi = 0;
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                multi += s.chars().filter(|c| !c.is_ascii()).count();
                out.push_str(s);
                break;
            }
            Err(e) => {
                let (ok, bad) = rest.split_at(e.valid_up_to());
                let s = std::str::from_utf8(ok).unwrap_or("");
                multi += s.chars().filter(|c| !c.is_ascii()).count();
                out.push_str(s);
                let n = e.error_len().unwrap_or(bad.len()).max(1).min(bad.len());
                out.push_str(&encoding_rs::WINDOWS_1252.decode_without_bom_handling(&bad[..n]).0);
                rest = &bad[n..];
                if rest.is_empty() {
                    break;
                }
            }
        }
    }
    (out, multi)
}

/// Detecta la codificación: BOM, UTF-16 sin BOM, UTF-8, mezcla o Windows-1252.
pub fn detect(bytes: &[u8]) -> (String, Enc) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return (decode_as(bytes, Enc::Utf8Bom), Enc::Utf8Bom);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return (decode_as(bytes, Enc::Utf16Le), Enc::Utf16Le);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return (decode_as(bytes, Enc::Utf16Be), Enc::Utf16Be);
    }
    // UTF-16 sin BOM: muchos ceros en posiciones alternas
    let sample = &bytes[..bytes.len().min(4096)];
    if sample.len() >= 4 {
        let even = sample.iter().step_by(2).filter(|&&b| b == 0).count();
        let odd = sample.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
        let half = sample.len() / 2;
        if odd * 10 > half * 4 && even * 10 < half {
            return (decode_as(bytes, Enc::Utf16Le), Enc::Utf16Le);
        }
        if even * 10 > half * 4 && odd * 10 < half {
            return (decode_as(bytes, Enc::Utf16Be), Enc::Utf16Be);
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), Enc::Utf8),
        Err(_) => {
            let (mixed, multi) = decode_mixed(bytes);
            if multi > 0 {
                (mixed, Enc::Utf8)
            } else {
                (decode_as(bytes, Enc::Cp1252), Enc::Cp1252)
            }
        }
    }
}

/// Repara texto con doble codificación ("canciÃ³n" -> "canción").
pub fn fix_mojibake(s: &str) -> Option<String> {
    let (bytes, _, bad) = encoding_rs::WINDOWS_1252.encode(s);
    if bad {
        return None;
    }
    match std::str::from_utf8(&bytes) {
        Ok(t) if t != s => Some(t.to_string()),
        _ => None,
    }
}

pub fn read_bytes(p: &Path) -> std::io::Result<Vec<u8>> {
    std::fs::read(p)
}

pub fn read_text(p: &Path) -> std::io::Result<(String, Enc, bool)> {
    let bytes = std::fs::read(p)?;
    let (text, enc) = detect(&bytes);
    let crlf = text.contains("\r\n");
    Ok((text.replace("\r\n", "\n"), enc, crlf))
}

pub fn write_text(p: &Path, s: &str, enc: Enc, crlf: bool) -> std::io::Result<Enc> {
    let s = if crlf { s.replace('\n', "\r\n") } else { s.to_string() };
    let single = |e: &'static encoding_rs::Encoding, tag: Enc| {
        let (bytes, _, unmappable) = e.encode(&s);
        if unmappable {
            // hay caracteres que no caben: guardar en UTF-8 para no perderlos
            std::fs::write(p, s.as_bytes()).map(|_| Enc::Utf8)
        } else {
            std::fs::write(p, &bytes[..]).map(|_| tag)
        }
    };
    match enc {
        Enc::Utf8 => std::fs::write(p, s.as_bytes()).map(|_| Enc::Utf8),
        Enc::Utf8Bom => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(s.as_bytes());
            std::fs::write(p, v).map(|_| Enc::Utf8Bom)
        }
        Enc::Cp1252 => single(encoding_rs::WINDOWS_1252, Enc::Cp1252),
        Enc::Latin9 => single(encoding_rs::ISO_8859_15, Enc::Latin9),
        Enc::Utf16Le | Enc::Utf16Be => {
            let mut v: Vec<u8> = if enc == Enc::Utf16Le { vec![0xFF, 0xFE] } else { vec![0xFE, 0xFF] };
            for u in s.encode_utf16() {
                let b = if enc == Enc::Utf16Le { u.to_le_bytes() } else { u.to_be_bytes() };
                v.extend_from_slice(&b);
            }
            std::fs::write(p, v).map(|_| enc)
        }
    }
}

#[cfg(test)]
mod enc_tests {
    use super::*;

    #[test]
    fn detects() {
        assert_eq!(detect("año ñ".as_bytes()), ("año ñ".to_string(), Enc::Utf8));
        assert_eq!(detect(&[b'a', 0xF1, b'o']), ("año".to_string(), Enc::Cp1252));
        // mezcla: UTF-8 con un byte Windows-1252 suelto
        let mut m = "canción ".as_bytes().to_vec();
        m.push(0xE9);
        assert_eq!(detect(&m), ("canción é".to_string(), Enc::Utf8));
        let mut u16 = vec![0xFF, 0xFE];
        for u in "José".encode_utf16() {
            u16.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(detect(&u16).0, "José");
        let mut nobom = Vec::new();
        for u in "SELECT 'Ángel' FROM dual".encode_utf16() {
            nobom.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(detect(&nobom), ("SELECT 'Ángel' FROM dual".to_string(), Enc::Utf16Le));
        assert_eq!(fix_mojibake("canciÃ³n").as_deref(), Some("canción"));
        assert_eq!(fix_mojibake("canción"), None);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum LogKind {
    Info,
    Ok,
    Err,
    Output,
}

pub struct LogLine {
    pub kind: LogKind,
    pub text: String,
}

#[derive(Default)]
pub struct FindState {
    pub open: bool,
    pub replace: bool,
    pub query: String,
    pub repl: String,
    pub case: bool,
    pub focus: bool,
}

pub struct AcPopup {
    pub items: Vec<Item>,
    pub sel: usize,
    pub start_char: usize,
    /// posición del cursor cuando se calculó (si se mueve sin escribir, se cierra)
    pub at: usize,
}

/// Lo que el editor pide a la aplicación tras dibujarse.
#[derive(Default)]
pub struct EditorOut {
    pub changed: bool,
    /// (sentencia, en nueva pestaña de resultados)
    pub run: Option<(Vec<String>, bool)>,
    pub needs: Vec<Need>,
    /// Ctrl+clic sobre un nombre: ver su definición
    pub describe: Option<String>,
}

/// Identificador (con esquema y comillas) alrededor de la posición `ci` (en caracteres).
pub fn ident_at(text: &str, ci: usize) -> Option<String> {
    let cs: Vec<char> = text.chars().collect();
    let ok = |c: char| c.is_alphanumeric() || "_$#.\"".contains(c);
    let mut a = ci.min(cs.len());
    while a > 0 && ok(cs[a - 1]) {
        a -= 1;
    }
    let mut b = ci.min(cs.len());
    while b < cs.len() && ok(cs[b]) {
        b += 1;
    }
    let w: String = cs[a..b].iter().collect();
    let w = w.trim_matches('.').to_string();
    (!w.is_empty() && w.chars().next().map_or(false, |c| c.is_alphabetic() || c == '"')).then_some(w)
}

#[derive(Default)]
struct HlCache {
    key: u64,
    galley: Option<Arc<Galley>>,
}

pub struct EditorTab {
    pub id: u64,
    pub title: String,
    pub path: Option<PathBuf>,
    pub enc: Enc,
    pub crlf: bool,
    pub text: String,
    pub dirty: bool,
    pub env: Option<u64>,
    pub results: Vec<ResultView>,
    /// None = pestaña "Salida"
    pub result_sel: Option<usize>,
    pub log: Vec<LogLine>,
    pub running: bool,
    pub run_started: Instant,
    /// Selección en caracteres (inicio, fin) ordenada.
    pub cursor: (usize, usize),
    pub find: FindState,
    pub dbms_output: bool,
    pub last_error: Option<String>,
    pub focus_editor: bool,
    scroll_to: Option<usize>,
    hl: HlCache,
    /// (hash del texto, [(línea, sentencia)])
    /// (hash del texto, [(línea, sentencia, byte inicio, byte fin)])
    stmt_lines: (u64, Vec<(usize, String, usize, usize)>),
    pub ac: Option<AcPopup>,
}

impl EditorTab {
    pub fn new(id: u64, title: String, text: String, env: Option<u64>) -> Self {
        EditorTab {
            id,
            title,
            path: None,
            enc: Enc::Utf8,
            crlf: cfg!(windows),
            text,
            dirty: false,
            env,
            results: Vec::new(),
            result_sel: None,
            log: Vec::new(),
            running: false,
            run_started: Instant::now(),
            cursor: (0, 0),
            find: FindState::default(),
            dbms_output: false,
            last_error: None,
            focus_editor: true,
            scroll_to: None,
            hl: HlCache::default(),
            stmt_lines: (0, Vec::new()),
            ac: None,
        }
    }

    pub fn editor_id(&self) -> egui::Id {
        egui::Id::new(("sql-editor", self.id))
    }

    pub fn log(&mut self, kind: LogKind, text: impl Into<String>) {
        self.log.push(LogLine { kind, text: text.into() });
        if self.log.len() > 5000 {
            self.log.drain(0..1000);
        }
    }

    pub fn selection(&self) -> Option<String> {
        let (a, b) = self.cursor;
        if a == b {
            return None;
        }
        let s: String = self.text.chars().skip(a).take(b - a).collect();
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    }

    pub fn cursor_byte(&self) -> usize {
        char_to_byte(&self.text, self.cursor.0)
    }

    pub fn line_col(&self) -> (usize, usize) {
        let mut line = 1;
        let mut col = 1;
        for ch in self.text.chars().take(self.cursor.0) {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        (line, col)
    }
}

pub fn char_to_byte(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(s.len())
}

fn find_all(text: &str, q: &str, case: bool) -> Vec<(usize, usize)> {
    let norm = |c: char| if case { c } else { c.to_lowercase().next().unwrap_or(c) };
    let t: Vec<char> = text.chars().map(norm).collect();
    let n: Vec<char> = q.chars().map(norm).collect();
    let mut res = Vec::new();
    if n.is_empty() || n.len() > t.len() {
        return res;
    }
    let mut i = 0;
    while i + n.len() <= t.len() {
        if t[i..i + n.len()] == n[..] {
            res.push((i, i + n.len()));
            i += n.len();
        } else {
            i += 1;
        }
    }
    res
}

/// Selecciona un rango (en caracteres) en el editor y le da el foco.
pub fn select(ctx: &egui::Context, tab: &mut EditorTab, a: usize, b: usize) {
    let id = tab.editor_id();
    let mut st = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    st.cursor
        .set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
    st.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
    tab.cursor = (a.min(b), a.max(b));
    tab.scroll_to = Some(a);
}

pub fn find_next(ctx: &egui::Context, tab: &mut EditorTab, forward: bool) {
    let ms = find_all(&tab.text, &tab.find.query, tab.find.case);
    if ms.is_empty() {
        return;
    }
    let (a, b) = tab.cursor;
    let m = if forward {
        ms.iter().find(|m| m.0 >= b).or(ms.first())
    } else {
        ms.iter().rev().find(|m| m.0 < a).or(ms.last())
    };
    if let Some(&(s, e)) = m {
        select(ctx, tab, s, e);
    }
}

fn replace_current(ctx: &egui::Context, tab: &mut EditorTab) {
    let ms = find_all(&tab.text, &tab.find.query, tab.find.case);
    if ms.contains(&tab.cursor) {
        let (a, b) = tab.cursor;
        let (ba, bb) = (char_to_byte(&tab.text, a), char_to_byte(&tab.text, b));
        let repl = tab.find.repl.clone();
        tab.text.replace_range(ba..bb, &repl);
        tab.dirty = true;
        let end = a + repl.chars().count();
        tab.cursor = (end, end);
    }
    find_next(ctx, tab, true);
}

fn replace_all(tab: &mut EditorTab) -> usize {
    let ms = find_all(&tab.text, &tab.find.query, tab.find.case);
    // convertir a bytes una sola vez
    let idx: Vec<usize> = tab.text.char_indices().map(|(b, _)| b).chain([tab.text.len()]).collect();
    let mut out = String::with_capacity(tab.text.len());
    let mut last = 0;
    for &(a, b) in &ms {
        out.push_str(&tab.text[last..idx[a]]);
        out.push_str(&tab.find.repl);
        last = idx[b];
    }
    out.push_str(&tab.text[last..]);
    if !ms.is_empty() {
        tab.text = out;
        tab.dirty = true;
    }
    ms.len()
}

pub fn insert_at_cursor(ctx: &egui::Context, tab: &mut EditorTab, s: &str) {
    let (a, b) = tab.cursor;
    let (ba, bb) = (char_to_byte(&tab.text, a), char_to_byte(&tab.text, b));
    tab.text.replace_range(ba..bb, s);
    tab.dirty = true;
    let end = a + s.chars().count();
    select(ctx, tab, end, end);
}

fn find_bar(ui: &mut egui::Ui, tab: &mut EditorTab) {
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        let r = ui.add(
            egui::TextEdit::singleline(&mut tab.find.query)
                .hint_text("Buscar…")
                .desired_width(220.0),
        );
        if tab.find.focus {
            r.request_focus();
            tab.find.focus = false;
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        ui.toggle_value(&mut tab.find.case, "Aa").on_hover_text("Distinguir mayúsculas");
        if ui.small_button("⏶").on_hover_text("Anterior (Shift+F3)").clicked() {
            find_next(&ctx, tab, false);
        }
        if ui.small_button("⏷").on_hover_text("Siguiente (F3)").clicked() || enter {
            find_next(&ctx, tab, true);
        }
        if tab.text.len() < 2_000_000 && !tab.find.query.is_empty() {
            let c = find_all(&tab.text, &tab.find.query, tab.find.case).len();
            ui.label(RichText::new(format!("{c} coincidencias")).small().weak());
        }
        ui.toggle_value(&mut tab.find.replace, "Reemplazar");
        if tab.find.replace {
            ui.add(
                egui::TextEdit::singleline(&mut tab.find.repl)
                    .hint_text("Reemplazar por…")
                    .desired_width(180.0),
            );
            if ui.small_button("Reemplazar").clicked() {
                replace_current(&ctx, tab);
            }
            if ui.small_button("Todo").clicked() {
                let n = replace_all(tab);
                tab.log(LogKind::Info, format!("{n} reemplazos"));
            }
        }
        if ui.small_button("✖").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
            tab.find.open = false;
            tab.focus_editor = true;
        }
    });
    ui.separator();
}

fn text_hash(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn ac_accept(ctx: &egui::Context, tab: &mut EditorTab, idx: usize) {
    let Some(p) = tab.ac.take() else { return };
    let Some(item) = p.items.get(idx) else { return };
    let end = tab.cursor.1.max(p.start_char);
    let (ba, bb) = (char_to_byte(&tab.text, p.start_char), char_to_byte(&tab.text, end));
    tab.text.replace_range(ba..bb, &item.insert);
    tab.dirty = true;
    let new = p.start_char + item.insert.chars().count();
    select(ctx, tab, new, new);
}

/// Dibuja el editor: margen con números de línea y un botón ▶ por sentencia,
/// resaltado de sintaxis cacheado y autocompletado.
pub fn editor_ui(ui: &mut egui::Ui, tab: &mut EditorTab, colors: &highlight::SyntaxColors, wrap: bool, font_size: f32, meta: &Meta) -> EditorOut {
    let mut res = EditorOut::default();
    let id = tab.editor_id();
    let ctx = ui.ctx().clone();
    let has_focus = ctx.memory(|m| m.has_focus(id));

    // ---- teclas del autocompletado (antes de que el editor las procese)
    let mut force_ac = false;
    let mut accept = None;
    if has_focus {
        force_ac = ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::CTRL, Key::Space)));
        if let Some(p) = &mut tab.ac {
            let n = p.items.len();
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    p.sel = (p.sel + 1).min(n.saturating_sub(1));
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    p.sel = p.sel.saturating_sub(1);
                }
                if i.consume_key(Modifiers::NONE, Key::PageDown) {
                    p.sel = (p.sel + 10).min(n.saturating_sub(1));
                }
                if i.consume_key(Modifiers::NONE, Key::PageUp) {
                    p.sel = p.sel.saturating_sub(10);
                }
                if i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab) {
                    accept = Some(p.sel);
                }
            });
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                tab.ac = None;
            }
        }
    } else if !ctx.memory(|m| m.focused().is_none()) {
        // el foco está en otro control: cerrar la lista
        tab.ac = None;
    }
    if let Some(i) = accept {
        ac_accept(&ctx, tab, i);
    }

    if tab.find.open {
        find_bar(ui, tab);
    }
    let ppp = ctx.pixels_per_point();
    let font = egui::FontId::monospace(font_size);

    // ---- sentencias (para los botones ▶ del margen), recalculadas sólo si cambia el texto
    let h = text_hash(&tab.text);
    if tab.stmt_lines.0 != h || (tab.stmt_lines.1.is_empty() && !tab.text.trim().is_empty()) {
        let mut v = Vec::new();
        let mut line = 0;
        let mut pos = 0;
        for st in sqlsplit::split(&tab.text, true) {
            line += tab.text[pos..st.start].bytes().filter(|&b| b == b'\n').count();
            pos = st.start;
            v.push((line, st.text, st.start, st.end));
        }
        tab.stmt_lines = (h, v);
    }

    let lines = tab.text.bytes().filter(|&b| b == b'\n').count() + 1;
    let digit_w = ui.fonts(|f| f.glyph_width(&font, '0'));
    let num_w = digit_w * (lines.to_string().len().max(2) as f32);
    let gutter_w = num_w + 26.0;
    let gutter_color = highlight::c32(colors.line_numbers);
    let run_color = egui::Color32::from_rgb(0x4a, 0xa3, 0x5a);
    let sel_color = egui::Color32::from_rgb(0xe0, 0x9b, 0x2d);

    // selección actual (del fotograma anterior: al pulsar en el margen el editor pierde el foco)
    let sel = {
        let (a, b) = tab.cursor;
        if a != b {
            let (ba, bb) = (char_to_byte(&tab.text, a), char_to_byte(&tab.text, b));
            let t = tab.text[ba..bb].to_string();
            (!t.trim().is_empty()).then_some((ba, bb, t))
        } else {
            None
        }
    };
    let text = &mut tab.text;
    let hl = &mut tab.hl;
    let mut layouter = |ui: &egui::Ui, s: &str, wrap_w: f32| -> Arc<Galley> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        colors.hash(&mut h);
        if wrap {
            wrap_w.to_bits().hash(&mut h);
        }
        font_size.to_bits().hash(&mut h);
        ppp.to_bits().hash(&mut h);
        let key = h.finish();
        if let Some(g) = &hl.galley {
            if hl.key == key {
                return g.clone();
            }
        }
        let mut job = highlight::layout_job(s, colors, font_size);
        if wrap {
            job.wrap.max_width = wrap_w;
        }
        let g = ui.fonts(|f| f.layout_job(job));
        hl.key = key;
        hl.galley = Some(g.clone());
        g
    };

    let mut out_cursor = None;
    let mut cursor_pos: Option<egui::Pos2> = None;
    let scroll_to = tab.scroll_to.take();
    let stmt_lines = &tab.stmt_lines.1;
    let tab_id = tab.id;
    let mut run_req: Option<(Vec<String>, bool)> = None;
    ui.painter().rect_filled(ui.available_rect_before_wrap(), 0.0, highlight::c32(colors.background));
    let scroll = if wrap { egui::ScrollArea::vertical() } else { egui::ScrollArea::both() };
    scroll
        .id_salt(("ed-scroll", tab_id, wrap))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let gutter_left = ui.cursor().left();
                ui.add_space(gutter_w);
                let out = egui::TextEdit::multiline(text)
                    .id(id)
                    .code_editor()
                    .frame(false)
                    .lock_focus(true)
                    .margin(egui::Margin::symmetric(4.0, 4.0))
                    .desired_width(if wrap { ui.available_width() } else { f32::INFINITY })
                    .desired_rows(30)
                    .layouter(&mut layouter)
                    .show(ui);
                res.changed = out.response.changed();
                if out.response.clicked() && ui.input(|i| i.modifiers.command) {
                    if let Some(cr) = out.cursor_range {
                        let ci = cr.primary.ccursor.index;
                        res.describe = ident_at(text, ci).map(|w| {
                            // si es un alias de la sentencia, usar la tabla a la que se refiere
                            let b = char_to_byte(text, ci);
                            let refs = sqlsplit::at_cursor(text, b).map(|st| complete::table_refs(&st.text)).unwrap_or_default();
                            let first = w.split('.').next().unwrap_or(&w).to_uppercase();
                            refs.iter()
                                .find(|(_, a)| a.as_ref().map_or(false, |a| a.to_uppercase() == first))
                                .map(|(t, _)| t.clone())
                                .unwrap_or(w)
                        });
                    }
                }
                if let Some(cr) = out.cursor_range {
                    let a = cr.primary.ccursor.index;
                    let b = cr.secondary.ccursor.index;
                    out_cursor = Some((a.min(b), a.max(b)));
                    let cur = out.galley.from_ccursor(CCursor::new(cr.primary.ccursor.index));
                    let r = out.galley.pos_from_cursor(&cur).translate(out.galley_pos.to_vec2());
                    cursor_pos = Some(r.left_bottom());
                }
                if let Some(ci) = scroll_to {
                    let cur = out.galley.from_ccursor(CCursor::new(ci));
                    let r = out.galley.pos_from_cursor(&cur).translate(out.galley_pos.to_vec2());
                    ui.scroll_to_rect(r.expand(40.0), Some(egui::Align::Center));
                }

                // ---- margen: números de línea y ▶ por sentencia
                let clip = ui.clip_rect();
                let painter = ui.painter().clone();
                let mut line = 0usize;
                let mut next_stmt = 0usize;
                let mut prev_newline = true;
                for row in &out.galley.rows {
                    if !prev_newline {
                        prev_newline = row.ends_with_newline;
                        continue;
                    }
                    let y = out.galley_pos.y + row.rect.min.y;
                    let row_h = row.rect.height().max(font_size);
                    while next_stmt < stmt_lines.len() && stmt_lines[next_stmt].0 < line {
                        next_stmt += 1;
                    }
                    if y + row_h >= clip.top() && y <= clip.bottom() {
                        painter.text(
                            egui::pos2(gutter_left + num_w + 2.0, y),
                            egui::Align2::RIGHT_TOP,
                            (line + 1).to_string(),
                            font.clone(),
                            gutter_color,
                        );
                        if next_stmt < stmt_lines.len() && stmt_lines[next_stmt].0 == line {
                            let rect = egui::Rect::from_min_size(
                                egui::pos2(gutter_left + num_w + 6.0, y),
                                egui::vec2(16.0, row_h),
                            );
                            let r = ui.interact(rect, egui::Id::new(("run-line", tab_id, line)), Sense::click());
                            let (_, st_text, st_a, st_b) = &stmt_lines[next_stmt];
                            // si hay una selección dentro de esta sentencia, se ejecuta sólo la selección
                            let sel_here = sel.as_ref().filter(|(sa, sb, _)| *sa < *st_b && *sb > *st_a);
                            let base = if sel_here.is_some() { sel_color } else { run_color };
                            let c = if r.hovered() { base } else { base.gamma_multiply(0.7) };
                            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "▶", egui::FontId::proportional(font_size * 0.8), c);
                            let stmts: Vec<String> = match sel_here {
                                Some((_, _, t)) => sqlsplit::split(t, false).into_iter().map(|s| s.text).collect(),
                                None => vec![st_text.clone()],
                            };
                            if r.clicked() {
                                let new_tab = ui.input(|i| i.modifiers.command);
                                run_req = Some((stmts.clone(), new_tab));
                            }
                            let tip = if sel_here.is_some() {
                                "Ejecutar el texto seleccionado\nCtrl+clic: en una pestaña de resultados nueva"
                            } else {
                                "Ejecutar esta sentencia\nCtrl+clic: en una pestaña de resultados nueva"
                            };
                            r.on_hover_text(tip).context_menu(|ui| {
                                let what = if sel_here.is_some() { "la selección" } else { "la sentencia" };
                                if ui.button(format!("▶ Ejecutar {what} (resultado actual)")).clicked() {
                                    run_req = Some((stmts.clone(), false));
                                    ui.close_menu();
                                }
                                if ui.button(format!("▶+ Ejecutar {what} en nueva pestaña de resultados")).clicked() {
                                    run_req = Some((stmts.clone(), true));
                                    ui.close_menu();
                                }
                            });
                        }
                    }
                    line += 1;
                    prev_newline = row.ends_with_newline;
                }
            });
        });
    if run_req.is_some() {
        // devolver el foco al editor para que la selección siga visible
        tab.focus_editor = true;
    }
    res.run = run_req.filter(|(v, _)| !v.is_empty());
    let prev_cursor = tab.cursor;
    if let Some(c) = out_cursor {
        tab.cursor = c;
    }
    if tab.focus_editor {
        ctx.memory_mut(|m| m.request_focus(id));
        tab.focus_editor = false;
    }
    if res.changed {
        tab.dirty = true;
    }

    // ---- autocompletado
    let cur = tab.cursor.0;
    let single = tab.cursor.0 == tab.cursor.1;
    if tab.ac.is_some() && !res.changed && !force_ac && prev_cursor != tab.cursor {
        if tab.ac.as_ref().map_or(true, |p| p.at != cur) {
            tab.ac = None;
        }
    }
    if single && (force_ac || res.changed || tab.ac.is_some()) {
        let typed_dot = res.changed && cur > 0 && tab.text.chars().nth(cur - 1) == Some('.');
        match complete::context(&tab.text, cur) {
            Some(cx) => {
                let plen = cx.prefix.chars().count();
                let open = force_ac
                    || tab.ac.is_some()
                    || typed_dot
                    || (res.changed && (plen >= 2 || (plen >= 1 && cx.qualifier.is_some())));
                if res.changed && plen == 0 && cx.qualifier.is_none() && !force_ac {
                    tab.ac = None;
                } else if open {
                    let items = complete::candidates(&cx, meta, &mut res.needs);
                    if items.is_empty() {
                        tab.ac = None;
                    } else {
                        let sel = tab.ac.as_ref().map_or(0, |p| p.sel).min(items.len() - 1);
                        tab.ac = Some(AcPopup { items, sel, start_char: cx.start_char, at: cur });
                    }
                }
            }
            None => tab.ac = None,
        }
    } else if !single {
        tab.ac = None;
    }

    // ---- lista de sugerencias
    let mut clicked = None;
    if let (Some(p), Some(pos)) = (&tab.ac, cursor_pos) {
        egui::Area::new(egui::Id::new(("ac-popup", tab_id)))
            .order(egui::Order::Foreground)
            .fixed_pos(pos + egui::vec2(0.0, 2.0))
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).inner_margin(4.0).show(ui, |ui| {
                    ui.set_min_width(300.0);
                    let first = p.sel.saturating_sub(9);
                    for (i, it) in p.items.iter().enumerate().skip(first).take(10) {
                        let (icon, col) = match it.kind {
                            Kind::Column => ("▪", egui::Color32::from_rgb(0x4a, 0xa3, 0xd8)),
                            Kind::Alias => ("•", egui::Color32::from_rgb(0xb0, 0x8c, 0xe0)),
                            Kind::Table => ("■", egui::Color32::from_rgb(0x4a, 0xa3, 0x5a)),
                            Kind::Schema => ("♦", egui::Color32::from_rgb(0xe0, 0x9b, 0x2d)),
                            Kind::Keyword => ("k", egui::Color32::GRAY),
                        };
                        let mut job = egui::text::LayoutJob::default();
                        job.append(&format!("{icon} "), 0.0, egui::TextFormat { color: col, font_id: egui::FontId::monospace(font_size * 0.9), ..Default::default() });
                        job.append(&it.label, 0.0, egui::TextFormat { color: ui.visuals().text_color(), font_id: egui::FontId::monospace(font_size * 0.9), ..Default::default() });
                        if !it.detail.is_empty() {
                            job.append(&format!("   {}", it.detail), 0.0, egui::TextFormat { color: ui.visuals().weak_text_color(), font_id: egui::FontId::proportional(font_size * 0.8), ..Default::default() });
                        }
                        if ui.selectable_label(i == p.sel, job).clicked() {
                            clicked = Some(i);
                        }
                    }
                    ui.label(RichText::new(format!("{} sugerencias · ⏶⏷ Enter/Tab · Esc", p.items.len())).small().weak());
                });
            });
    }
    if let Some(i) = clicked {
        ac_accept(&ctx, tab, i);
        res.changed = true;
    }
    if accept.is_some() {
        res.changed = true;
    }
    res
}
