//! Exportación a Excel (.xlsx) con cabecera en negrita, filtros y panel fijo.

use crate::db::ColMeta;
use rust_xlsxwriter::{Color, Format, Workbook, Worksheet, XlsxError};
use std::path::Path;

fn e(err: XlsxError) -> String {
    err.to_string()
}

pub struct XlsxOut {
    ws: Worksheet,
    numeric: Vec<bool>,
    widths: Vec<usize>,
    pub rows: u32,
}

impl XlsxOut {
    pub fn new(cols: &[ColMeta]) -> Result<Self, String> {
        let mut ws = Worksheet::new();
        ws.set_name("Resultados").map_err(e)?;
        let bold = Format::new()
            .set_bold()
            .set_background_color(Color::RGB(0xDDEBF7));
        for (c, col) in cols.iter().enumerate() {
            ws.write_string_with_format(0, c as u16, &col.name, &bold).map_err(e)?;
        }
        ws.set_freeze_panes(1, 0).map_err(e)?;
        Ok(XlsxOut {
            ws,
            numeric: cols.iter().map(|c| c.numeric).collect(),
            widths: cols.iter().map(|c| c.name.chars().count()).collect(),
            rows: 0,
        })
    }

    pub fn push(&mut self, vals: &[Option<String>]) -> Result<(), String> {
        self.rows += 1;
        let r = self.rows;
        for (c, v) in vals.iter().enumerate() {
            let Some(s) = v else { continue };
            let col = c as u16;
            if self.numeric.get(c).copied().unwrap_or(false) {
                // > 15 dígitos perdería precisión en Excel: se deja como texto
                let digits = s.chars().filter(|ch| ch.is_ascii_digit()).count();
                if digits <= 15 {
                    if let Ok(f) = s.parse::<f64>() {
                        self.ws.write_number(r, col, f).map_err(e)?;
                        self.track(c, s.len());
                        continue;
                    }
                }
            }
            let text: String = if s.len() > 32_000 { s.chars().take(32_000).collect() } else { s.clone() };
            self.ws.write_string(r, col, &text).map_err(e)?;
            self.track(c, text.chars().count());
        }
        Ok(())
    }

    fn track(&mut self, c: usize, len: usize) {
        if let Some(w) = self.widths.get_mut(c) {
            *w = (*w).max(len.min(60));
        }
    }

    pub fn save(mut self, path: &Path) -> Result<usize, String> {
        for (c, w) in self.widths.iter().enumerate() {
            self.ws.set_column_width(c as u16, (*w as f64 + 2.0).max(8.0)).map_err(e)?;
        }
        if !self.widths.is_empty() {
            self.ws
                .autofilter(0, 0, self.rows, (self.widths.len() - 1) as u16)
                .map_err(e)?;
        }
        let mut wb = Workbook::new();
        wb.push_worksheet(self.ws);
        wb.save(path).map_err(e)?;
        Ok(self.rows as usize)
    }
}

/// Exporta filas ya cargadas en memoria.
pub fn write_rows(path: &Path, cols: &[ColMeta], rows: &[Vec<Option<String>>]) -> Result<usize, String> {
    let mut x = XlsxOut::new(cols)?;
    for r in rows.iter().take(1_048_575) {
        x.push(r)?;
    }
    x.save(path)
}
