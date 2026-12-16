//! Tabla de resultados virtualizada y editable (como el editor de datos de DBeaver):
//! los cambios quedan pendientes hasta "Guardar"; luego Commit/Rollback.

use crate::db::{DmlOp, ResultData};
use crate::sqlgen;
use eframe::egui::{self, Color32, Key, Modifiers, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_UID: AtomicU64 = AtomicU64::new(1);

pub enum GridAction {
    Apply,
    Commit,
    Rollback,
    Discard,
    ExportLoaded,
    ExportFull,
    Requery { all: bool },
    /// Abrir SQL generado en una pestaña nueva del editor
    OpenSql(String),
    /// Ver el contenido completo de una celda (CLOB, BLOB, texto largo)
    ViewValue { key: usize, col: usize },
}

/// Registros que se ven a la vez en la vista registro.
const REC: usize = 10;

pub struct Editing {
    row: usize,
    col: usize,
    buf: String,
    fresh: bool,
}

pub struct ResultView {
    pub uid: u64,
    pub data: ResultData,
    /// (fila original, columna) -> nuevo valor
    pub edits: HashMap<(usize, usize), Option<String>>,
    pub deleted: HashSet<usize>,
    pub inserted: Vec<Vec<Option<String>>>,
    editing: Option<Editing>,
    /// (clave de fila, columna) seleccionada
    sel: Option<(usize, usize)>,
    order: Vec<usize>,
    sort: Option<(usize, bool)>,
    /// Barra de valor: (celda, texto que se está escribiendo)
    valbar: Option<((usize, usize), String)>,
    /// Filas seleccionadas (claves) y ancla para Mayús+clic (índice visible)
    sel_rows: BTreeSet<usize>,
    anchor: Option<usize>,
    /// Vista registro: columnas como filas, registros como columnas
    record: bool,
    rec_start: usize,
    /// Exportación a SQL
    pub sql_table: String,
    sql_all: bool,
    key_cols: BTreeSet<usize>,
    keys_touched: bool,
    pub pk: Option<Vec<String>>,
}

/// Estado de la transacción del entorno, para mostrar Commit/Rollback en la tabla.
#[derive(Clone, Copy, Default)]
pub struct TxInfo {
    pub connected: bool,
    pub autocommit: bool,
    pub pending: bool,
}

impl ResultView {
    pub fn new(data: ResultData) -> Self {
        let order = (0..data.rows.len()).collect();
        let sql_table = data
            .table
            .clone()
            .or_else(|| crate::complete::table_refs(&data.sql).first().map(|t| t.0.clone()))
            .unwrap_or_default();
        ResultView {
            uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
            data,
            edits: HashMap::new(),
            deleted: HashSet::new(),
            inserted: Vec::new(),
            editing: None,
            sel: None,
            order,
            sort: None,
            valbar: None,
            sel_rows: BTreeSet::new(),
            anchor: None,
            record: false,
            rec_start: 0,
            sql_table,
            sql_all: false,
            key_cols: BTreeSet::new(),
            keys_touched: false,
            pk: None,
        }
    }

    /// Recibe la clave primaria de la tabla: se usa como WHERE por defecto.
    pub fn set_pk(&mut self, cols: Vec<String>) {
        if !self.keys_touched {
            self.key_cols = self
                .data
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| cols.iter().any(|k| k.eq_ignore_ascii_case(&c.name)))
                .map(|(i, _)| i)
                .collect();
        }
        self.pk = Some(cols);
    }

    /// Claves de fila en el orden en que se ven.
    fn disp(&self) -> Vec<usize> {
        let n = self.data.rows.len();
        self.order.iter().copied().chain(n..n + self.inserted.len()).collect()
    }

    /// Filas seleccionadas en orden visible (o la de la celda activa).
    fn selected_keys(&self) -> Vec<usize> {
        let v: Vec<usize> = self.disp().into_iter().filter(|k| self.sel_rows.contains(k)).collect();
        if v.is_empty() {
            self.sel.map(|s| vec![s.0]).filter(|v| v[0] < self.data.rows.len() + self.inserted.len()).unwrap_or_default()
        } else {
            v
        }
    }

    fn gen_sql(&self, kind: sqlgen::Kind, all: bool) -> String {
        let ncols = self.data.columns.len();
        let keys: Vec<usize> = if all {
            self.disp().into_iter().filter(|k| !self.deleted.contains(k)).collect()
        } else {
            self.selected_keys()
        };
        if keys.is_empty() {
            return "-- No hay filas seleccionadas\n".into();
        }
        let rows: Vec<Vec<Option<String>>> = keys
            .iter()
            .map(|&k| (0..ncols).map(|c| self.value(k, c).map(String::from)).collect())
            .collect();
        let table = if self.sql_table.trim().is_empty() { "TABLA" } else { self.sql_table.trim() };
        let kc: Vec<usize> = self.key_cols.iter().copied().collect();
        sqlgen::generate(kind, table, &self.data.columns, &rows, &kc)
    }

    pub fn editable(&self) -> bool {
        self.data.table.is_some() && self.data.rowids.is_some()
    }

    pub fn pending(&self) -> usize {
        self.edits.len() + self.deleted.len() + self.inserted.len()
    }

    pub fn discard(&mut self) {
        self.edits.clear();
        self.deleted.clear();
        self.inserted.clear();
        self.editing = None;
        self.valbar = None;
    }

    /// SQL que se ejecutará al validar (para revisarlo antes).
    pub fn ops_preview(&self) -> String {
        let table = self.data.table.as_deref().unwrap_or("?");
        let q = |v: &Option<String>| match v {
            None => "NULL".to_string(),
            Some(s) => format!("'{}'", s.replace('\'', "''")),
        };
        let mut out = Vec::new();
        for op in self.build_ops() {
            out.push(match op {
                DmlOp::Update { cols, .. } => format!(
                    "UPDATE {table} SET {} WHERE ROWID = …",
                    cols.iter().map(|(c, v)| format!("{c} = {}", q(v))).collect::<Vec<_>>().join(", ")
                ),
                DmlOp::Insert { cols } => format!(
                    "INSERT INTO {table} ({}) VALUES ({})",
                    cols.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>().join(", "),
                    cols.iter().map(|(_, v)| q(v)).collect::<Vec<_>>().join(", ")
                ),
                DmlOp::Delete { .. } => format!("DELETE FROM {table} WHERE ROWID = …"),
            });
        }
        out.join("\n")
    }

    /// Valor actual de una celda (con los cambios pendientes).
    pub fn cell_value(&self, key: usize, c: usize) -> Option<String> {
        self.value(key, c).map(String::from)
    }

    fn value(&self, key: usize, c: usize) -> Option<&str> {
        let n = self.data.rows.len();
        if key >= n {
            self.inserted[key - n][c].as_deref()
        } else if let Some(v) = self.edits.get(&(key, c)) {
            v.as_deref()
        } else {
            self.data.rows[key][c].as_deref()
        }
    }

    fn set_value(&mut self, key: usize, c: usize, v: Option<String>) {
        let n = self.data.rows.len();
        // En Oracle la cadena vacía es NULL
        let v = v.filter(|s| !s.is_empty());
        self.valbar = None;
        if key >= n {
            self.inserted[key - n][c] = v;
        } else if self.data.rows[key][c] == v {
            self.edits.remove(&(key, c));
        } else {
            self.edits.insert((key, c), v);
        }
    }

    fn toggle_delete(&mut self, key: usize) {
        let n = self.data.rows.len();
        if key >= n {
            self.inserted.remove(key - n);
            self.sel = None;
        } else if !self.deleted.remove(&key) {
            self.deleted.insert(key);
        }
    }

    pub fn build_ops(&self) -> Vec<DmlOp> {
        let mut ops = Vec::new();
        let Some(rowids) = &self.data.rowids else { return ops };
        let names: Vec<&str> = self.data.columns.iter().map(|c| c.name.as_str()).collect();
        let mut by_row: HashMap<usize, Vec<(String, Option<String>)>> = HashMap::new();
        for (&(r, c), v) in &self.edits {
            if !self.deleted.contains(&r) {
                by_row.entry(r).or_default().push((names[c].to_string(), v.clone()));
            }
        }
        let mut rows: Vec<_> = by_row.into_iter().collect();
        rows.sort_by_key(|(r, _)| *r);
        for (r, cols) in rows {
            ops.push(DmlOp::Update { rowid: rowids[r].clone(), cols });
        }
        let mut dels: Vec<_> = self.deleted.iter().copied().collect();
        dels.sort();
        for r in dels {
            ops.push(DmlOp::Delete { rowid: rowids[r].clone() });
        }
        for row in &self.inserted {
            let cols: Vec<(String, Option<String>)> = row
                .iter()
                .enumerate()
                .filter(|(_, v)| v.is_some())
                .map(|(c, v)| (names[c].to_string(), v.clone()))
                .collect();
            ops.push(DmlOp::Insert { cols });
        }
        ops
    }

    /// Filas visibles (orden actual, con cambios aplicados), para exportar/copiar.
    pub fn visible_rows(&self) -> Vec<Vec<Option<String>>> {
        let ncols = self.data.columns.len();
        let n = self.data.rows.len();
        self.order
            .iter()
            .copied()
            .filter(|r| !self.deleted.contains(r))
            .chain(n..n + self.inserted.len())
            .map(|k| (0..ncols).map(|c| self.value(k, c).map(String::from)).collect())
            .collect()
    }

    pub fn to_tsv(&self) -> String {
        let mut s = self
            .data
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>()
            .join("\t");
        s.push('\n');
        for r in self.visible_rows() {
            let line: Vec<String> = r
                .into_iter()
                .map(|v| v.unwrap_or_default().replace(['\t', '\n', '\r'], " "))
                .collect();
            s.push_str(&line.join("\t"));
            s.push('\n');
        }
        s
    }

    fn sort_by(&mut self, c: usize) {
        let asc = match self.sort {
            Some((sc, a)) if sc == c => !a,
            _ => true,
        };
        self.sort = Some((c, asc));
        let rows = &self.data.rows;
        let numeric = self.data.columns[c].numeric;
        self.order.sort_by(|&a, &b| {
            use std::cmp::Ordering::*;
            let o = match (rows[a][c].as_deref(), rows[b][c].as_deref()) {
                (None, None) => Equal,
                (None, _) => Greater,
                (_, None) => Less,
                (Some(x), Some(y)) => {
                    if numeric {
                        let fx = x.parse::<f64>().unwrap_or(f64::MIN);
                        let fy = y.parse::<f64>().unwrap_or(f64::MIN);
                        fx.partial_cmp(&fy).unwrap_or(Equal)
                    } else {
                        x.cmp(y)
                    }
                }
            };
            if asc {
                o
            } else {
                o.reverse()
            }
        });
    }

    fn col_width(&self, c: usize) -> f32 {
        let name = self.data.columns[c].name.chars().count();
        let sample = self
            .data
            .rows
            .iter()
            .take(30)
            .map(|r| r[c].as_deref().map_or(6, |s| s.chars().count()))
            .max()
            .unwrap_or(6);
        (name.max(sample).min(40) as f32 * 7.5 + 18.0).clamp(50.0, 320.0)
    }
}

fn one_line(s: &str) -> String {
    let mut t: String = s.chars().take(300).collect();
    if t.contains(['\n', '\r']) {
        t = t.replace("\r\n", " ↩ ").replace(['\n', '\r'], " ↩ ");
    }
    t
}

/// Opciones de dibujo de la tabla.
#[derive(Clone, Copy)]
pub struct GridOpts {
    pub dark: bool,
    pub striped: bool,
    pub stripe: Color32,
    pub tx: TxInfo,
}

pub fn show(ui: &mut egui::Ui, rv: &mut ResultView, opts: &GridOpts) -> Option<GridAction> {
    let dark = opts.dark;
    let tx = opts.tx;
    let mut act = None;
    let ncols = rv.data.columns.len();
    let n = rv.data.rows.len();

    // ---------- barra de herramientas del resultado ----------
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{} filas{} · {} ms",
                n,
                if rv.data.truncated { "+" } else { "" },
                rv.data.elapsed_ms
            ))
            .small(),
        );
        if rv.data.truncated && ui.small_button("Cargar todo").clicked() {
            act = Some(GridAction::Requery { all: true });
        }
        ui.separator();
        if ui
            .selectable_label(rv.record, "📋 Registro")
            .on_hover_text("Vista registro: las columnas pasan a filas y cada registro se muestra al lado")
            .clicked()
        {
            rv.record = !rv.record;
            if rv.record {
                let d = rv.disp();
                rv.rec_start = rv.sel.and_then(|s| d.iter().position(|&k| k == s.0)).unwrap_or(0);
            }
        }
        if rv.record {
            let total = rv.order.len() + rv.inserted.len();
            let start = rv.rec_start.min(total.saturating_sub(1));
            if ui.add_enabled(start > 0, egui::Button::new("⏴").small()).on_hover_text("Registros anteriores").clicked() {
                rv.rec_start = start.saturating_sub(REC);
            }
            ui.label(RichText::new(format!("{}–{} de {}", if total == 0 { 0 } else { start + 1 }, (start + REC).min(total), total)).small());
            if ui.add_enabled(start + REC < total, egui::Button::new("⏵").small()).on_hover_text("Registros siguientes").clicked() {
                rv.rec_start = start + REC;
            }
        }
        let nsel = rv.sel_rows.len();
        if nsel > 1 {
            ui.label(RichText::new(format!("{nsel} filas seleccionadas")).small().weak());
        }
        ui.separator();
        if rv.editable() {
            ui.label(
                RichText::new(format!("✏ {}", rv.data.table.as_deref().unwrap_or("")))
                    .small()
                    .color(Color32::from_rgb(0x4a, 0xa3, 0x5a)),
            )
            .on_hover_text("Doble clic en una celda para editar. Los cambios quedan pendientes hasta Guardar.");
            if ui.small_button("➕ Fila").clicked() {
                rv.inserted.push(vec![None; ncols]);
            }
            if let Some((key, _)) = rv.sel {
                if ui.small_button("➖ Fila").on_hover_text("Marcar/desmarcar la fila seleccionada para borrar").clicked() {
                    rv.toggle_delete(key);
                }
            }
            let p = rv.pending();
            if p > 0 {
                ui.label(
                    RichText::new(format!("{p} cambio(s) sin validar"))
                        .small()
                        .color(Color32::from_rgb(0xe0, 0x9b, 0x2d)),
                );
                let tip = format!(
                    "Ejecuta en la base de datos:\n\n{}\n\n{}",
                    rv.ops_preview(),
                    if tx.autocommit { "Auto-commit activo: se confirmará al momento." } else { "Después podrás hacer Commit o Rollback." }
                );
                if ui.add(egui::Button::new(RichText::new("✔ Validar").strong())).on_hover_text(tip).clicked() {
                    act = Some(GridAction::Apply);
                }
                if ui.button("↩ Descartar").on_hover_text("Deshace los cambios no validados").clicked() {
                    act = Some(GridAction::Discard);
                }
            }
        } else {
            ui.label(RichText::new("solo lectura").small().weak())
                .on_hover_text("Sólo se editan SELECT simples sobre una tabla (sin JOIN, GROUP BY, DISTINCT…)");
        }
        if tx.connected && !tx.autocommit && tx.pending {
            ui.separator();
            ui.label(RichText::new("transacción pendiente").small().color(Color32::from_rgb(0xe0, 0x9b, 0x2d)));
            if ui.add(egui::Button::new(RichText::new("✔ Commit").strong().color(Color32::from_rgb(0x4a, 0xa3, 0x5a)))).clicked() {
                act = Some(GridAction::Commit);
            }
            if ui.button("✖ Rollback").clicked() {
                act = Some(GridAction::Rollback);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("Excel (todo)")
                .on_hover_text("Vuelve a ejecutar la consulta completa y exporta todas las filas")
                .clicked()
            {
                act = Some(GridAction::ExportFull);
            }
            if ui.small_button("Excel").on_hover_text("Exporta las filas cargadas").clicked() {
                act = Some(GridAction::ExportLoaded);
            }
            ui.menu_button("Exportar SQL", |ui| {
                ui.set_min_width(340.0);
                ui.horizontal(|ui| {
                    ui.label("Tabla:");
                    ui.add(egui::TextEdit::singleline(&mut rv.sql_table).desired_width(220.0).hint_text("ESQUEMA.TABLA"));
                });
                let nsel = rv.selected_keys().len();
                let total = rv.order.len() + rv.inserted.len() - rv.deleted.len();
                ui.radio_value(&mut rv.sql_all, false, format!("Filas seleccionadas ({nsel})"));
                ui.radio_value(&mut rv.sql_all, true, format!("Todas las filas cargadas ({total})"));
                ui.label(RichText::new("Ctrl+clic o Mayús+clic para seleccionar varias filas").small().weak());
                ui.separator();
                ui.label("Columnas clave para el WHERE de UPDATE / DELETE:");
                match &rv.pk {
                    Some(pk) if !pk.is_empty() => ui.label(RichText::new(format!("Clave primaria: {}", pk.join(", "))).small().weak()),
                    _ => ui.label(RichText::new("Sin marcar ninguna se usan todas las columnas").small().weak()),
                };
                egui::ScrollArea::vertical().max_height(160.0).id_salt("keycols").show(ui, |ui| {
                    for (i, col) in rv.data.columns.iter().enumerate() {
                        let mut on = rv.key_cols.contains(&i);
                        if ui.checkbox(&mut on, &col.name).changed() {
                            rv.keys_touched = true;
                            if on {
                                rv.key_cols.insert(i);
                            } else {
                                rv.key_cols.remove(&i);
                            }
                        }
                    }
                });
                ui.separator();
                for kind in [sqlgen::Kind::Insert, sqlgen::Kind::Update, sqlgen::Kind::Delete] {
                    ui.horizontal(|ui| {
                        ui.add_sized([60.0, 18.0], egui::Label::new(RichText::new(kind.label()).strong()));
                        if ui.button("Nueva pestaña").clicked() {
                            act = Some(GridAction::OpenSql(rv.gen_sql(kind, rv.sql_all)));
                            ui.close_menu();
                        }
                        if ui.button("Copiar").clicked() {
                            ui.ctx().copy_text(rv.gen_sql(kind, rv.sql_all));
                            ui.close_menu();
                        }
                        if ui.button("Guardar .sql…").clicked() {
                            let name = format!("{}_{}.sql", rv.sql_table.replace(['.', '"'], "_").to_lowercase(), kind.label().to_lowercase());
                            if let Some(p) = rfd::FileDialog::new().add_filter("SQL", &["sql"]).set_file_name(name).save_file() {
                                let _ = std::fs::write(p, rv.gen_sql(kind, rv.sql_all));
                            }
                            ui.close_menu();
                        }
                    });
                }
            });
            if ui.small_button("Copiar").on_hover_text("Copia como TSV (pegable en Excel)").clicked() {
                ui.ctx().copy_text(rv.to_tsv());
            }
            if ui.small_button("⟳").on_hover_text("Refrescar").clicked() {
                act = Some(GridAction::Requery { all: false });
            }
        });
    });

    if ncols == 0 {
        ui.label("(sin columnas)");
        return act;
    }

    // ---------- barra de valor de la celda seleccionada ----------
    if let Some((k, c)) = rv.sel {
        let valid = (k < n || k - n < rv.inserted.len()) && c < ncols;
        if valid {
            let cur = rv.value(k, c).map(String::from);
            if rv.valbar.as_ref().map(|v| v.0) != Some((k, c)) {
                rv.valbar = Some(((k, c), cur.clone().unwrap_or_default()));
            }
            let can_edit = rv.editable() && !rv.deleted.contains(&k);
            let mut set: Option<Option<String>> = None;
            ui.horizontal(|ui| {
                if ui.small_button("🔍").on_hover_text("Ver el contenido completo (textos largos, CLOB, BLOB)").clicked() {
                    act = Some(GridAction::ViewValue { key: k, col: c });
                }
                ui.label(RichText::new(format!("{}:", rv.data.columns[c].name)).strong().small());
                let id = egui::Id::new(("valbar", rv.uid));
                if let Some((_, buf)) = rv.valbar.as_mut() {
                    let w = (ui.available_width() - 150.0).max(80.0);
                    let r = ui.add_enabled(
                        can_edit,
                        egui::TextEdit::singleline(buf).id(id).desired_width(w).hint_text(if cur.is_none() { "[NULL]" } else { "" }),
                    );
                    if can_edit {
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if ui.small_button("Aplicar").on_hover_text("Cambia el valor (Enter)").clicked() || enter {
                            set = Some(Some(buf.clone()));
                        }
                        if ui.small_button("NULL").clicked() {
                            set = Some(None);
                        }
                    }
                }
            });
            if let Some(v) = set {
                rv.set_value(k, c, v);
                rv.valbar = None;
            }
        }
    }

    let editable = rv.editable();
    let widths: Vec<f32> = (0..ncols).map(|c| rv.col_width(c)).collect();
    let mod_bg = if dark { Color32::from_rgb(0x4d, 0x40, 0x12) } else { Color32::from_rgb(0xff, 0xf1, 0xb8) };
    let del_bg = if dark { Color32::from_rgb(0x55, 0x1e, 0x1e) } else { Color32::from_rgb(0xfb, 0xd5, 0xd5) };
    let ins_bg = if dark { Color32::from_rgb(0x1d, 0x45, 0x28) } else { Color32::from_rgb(0xd4, 0xf5, 0xdc) };
    let null_col = Color32::from_gray(if dark { 110 } else { 150 });

    let mut clicked_sort = None;
    let mut out = CellOut::default();
    let nrows = rv.order.len() + rv.inserted.len();
    {
        let view: &ResultView = &*rv;
        let cx = CellCtx {
            view,
            n,
            editable,
            editing_pos: view.editing.as_ref().map(|e| (e.row, e.col)),
            mod_bg,
            del_bg,
            ins_bg,
            null_col,
        };
        out.edit_buf = view.editing.as_ref().map(|e| (e.buf.clone(), e.fresh));
        let row_mark = |key: usize| {
            if key >= n {
                " +"
            } else if view.deleted.contains(&key) {
                " ✖"
            } else if (0..ncols).any(|c| view.edits.contains_key(&(key, c))) {
                " ✏"
            } else {
                ""
            }
        };

        ui.push_id((view.uid, view.record), |ui| {
            egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
                ui.visuals_mut().faint_bg_color = opts.stripe;
                if view.record {
                    // ---------- vista registro ----------
                    let disp = view.disp();
                    let start = view.rec_start.min(disp.len().saturating_sub(1));
                    let recs: Vec<(usize, usize)> =
                        disp.iter().copied().enumerate().skip(start).take(REC).collect();
                    let mut tb = TableBuilder::new(ui)
                        .striped(opts.striped)
                        .resizable(true)
                        .auto_shrink([false, false])
                        .max_scroll_height(f32::INFINITY)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::initial(170.0).at_least(60.0).clip(true));
                    for _ in &recs {
                        tb = tb.column(Column::initial(220.0).at_least(60.0).clip(true));
                    }
                    tb.header(22.0, |mut h| {
                        h.col(|ui| {
                            ui.label(RichText::new("Columna").weak());
                        });
                        for &(d, key) in &recs {
                            h.col(|ui| {
                                let selected = view.sel_rows.contains(&key);
                                let mut t = RichText::new(format!("Registro {}{}", d + 1, row_mark(key))).strong();
                                if selected {
                                    t = t.color(ui.visuals().hyperlink_color);
                                }
                                let r = ui.add(egui::Label::new(t).truncate().sense(Sense::click()));
                                if r.clicked() {
                                    out.new_sel = Some((key, 0, ui.input(|i| i.modifiers)));
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(20.0, ncols, |mut row| {
                            let c = row.index();
                            row.set_selected(view.sel.map(|s| s.1) == Some(c));
                            row.col(|ui| {
                                ui.label(RichText::new(&view.data.columns[c].name).strong())
                                    .on_hover_text(&view.data.columns[c].type_name);
                            });
                            for &(_, key) in &recs {
                                row.col(|ui| draw_cell(ui, &cx, &mut out, key, c));
                            }
                        });
                    });
                } else {
                    // ---------- vista tabla ----------
                    let mut tb = TableBuilder::new(ui)
                        .striped(opts.striped)
                        .resizable(true)
                        .auto_shrink([false, false])
                        .max_scroll_height(f32::INFINITY)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::exact(52.0));
                    for w in &widths {
                        tb = tb.column(Column::initial(*w).at_least(30.0).clip(true));
                    }
                    tb.header(22.0, |mut h| {
                        h.col(|ui| {
                            ui.label(RichText::new("#").weak());
                        });
                        for (c, col) in view.data.columns.iter().enumerate() {
                            h.col(|ui| {
                                let arrow = match view.sort {
                                    Some((sc, true)) if sc == c => " ⏶",
                                    Some((sc, false)) if sc == c => " ⏷",
                                    _ => "",
                                };
                                if ui
                                    .add(
                                        egui::Label::new(RichText::new(format!("{}{arrow}", col.name)).strong())
                                            .truncate()
                                            .sense(Sense::click()),
                                    )
                                    .on_hover_text(format!("{} · clic para ordenar", col.type_name))
                                    .clicked()
                                {
                                    clicked_sort = Some(c);
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(20.0, nrows, |mut row| {
                            let d = row.index();
                            let key = if d < view.order.len() { view.order[d] } else { n + d - view.order.len() };
                            let is_del = view.deleted.contains(&key);
                            row.set_selected(view.sel_rows.contains(&key) || (view.sel_rows.is_empty() && view.sel.map(|s| s.0) == Some(key)));
                            row.col(|ui| {
                                let r = ui.add(
                                    egui::Label::new(RichText::new(format!("{}{}", d + 1, row_mark(key))).weak().small())
                                        .sense(Sense::click()),
                                );
                                if r.clicked() {
                                    out.new_sel = Some((key, 0, ui.input(|i| i.modifiers)));
                                }
                                if r.secondary_clicked() && !view.sel_rows.contains(&key) {
                                    out.new_sel = Some((key, 0, Modifiers::NONE));
                                }
                                r.context_menu(|ui| {
                                    export_menu(ui, &mut out);
                                    if editable {
                                        ui.separator();
                                        let label = if is_del { "Restaurar fila" } else { "Eliminar fila" };
                                        if ui.button(label).clicked() {
                                            out.toggle_del = Some(key);
                                            ui.close_menu();
                                        }
                                    }
                                });
                            });
                            for c in 0..ncols {
                                row.col(|ui| draw_cell(ui, &cx, &mut out, key, c));
                            }
                        });
                    });
                }
            });
        });
    }
    if out.edit_buf_changed {
        if let (Some(e), Some((buf, fresh))) = (rv.editing.as_mut(), out.edit_buf.take()) {
            e.buf = buf;
            e.fresh = fresh;
        }
    }
    let CellOut { start_edit, commit_edit, cancel_edit, toggle_del, new_sel, export, view, .. } = out;
    if let Some((key, col)) = view {
        act = Some(GridAction::ViewValue { key, col });
    }
    if let Some(kind) = export {
        // la fila del clic derecho ya quedó seleccionada antes de abrir el menú
        act = Some(GridAction::OpenSql(rv.gen_sql(kind, false)));
    }

    // ---------- aplicar interacciones ----------
    if let Some((k, c, m)) = new_sel {
        let disp = rv.disp();
        let di = disp.iter().position(|&x| x == k);
        if m.command {
            if !rv.sel_rows.remove(&k) {
                rv.sel_rows.insert(k);
            }
            rv.anchor = di;
        } else if m.shift {
            match (rv.anchor.filter(|a| *a < disp.len()), di) {
                (Some(a), Some(b)) => rv.sel_rows = disp[a.min(b)..=a.max(b)].iter().copied().collect(),
                _ => {
                    rv.sel_rows = [k].into();
                    rv.anchor = di;
                }
            }
        } else {
            rv.sel_rows = [k].into();
            rv.anchor = di;
        }
        rv.sel = Some((k, c));
    }
    if let Some(c) = clicked_sort {
        rv.sort_by(c);
    }
    if cancel_edit {
        rv.editing = None;
    }
    if let Some((k, c, v)) = commit_edit {
        rv.set_value(k, c, v);
        rv.editing = None;
    }
    if let Some((k, c)) = start_edit {
        let buf = rv.value(k, c).unwrap_or("").to_string();
        rv.editing = Some(Editing { row: k, col: c, buf, fresh: true });
        rv.sel = Some((k, c));
    }
    if let Some(k) = toggle_del {
        rv.toggle_delete(k);
    }
    // Ctrl+C sobre la celda seleccionada (si no hay ningún campo de texto con foco)
    if let Some((k, c)) = rv.sel {
        let nothing_focused = ui.ctx().memory(|m| m.focused().is_none());
        let copy = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        if nothing_focused && copy && (k < n || k - n < rv.inserted.len()) {
            ui.ctx().copy_text(rv.value(k, c).unwrap_or("").to_string());
        }
        // F2 / Enter para editar la celda seleccionada
        if editable && nothing_focused && rv.editing.is_none() && !rv.deleted.contains(&k) {
            let typed: String = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| if let egui::Event::Text(t) = e { Some(t.as_str()) } else { None })
                    .collect()
            });
            if ui.input(|i| i.key_pressed(Key::F2)) {
                let buf = rv.value(k, c).unwrap_or("").to_string();
                rv.editing = Some(Editing { row: k, col: c, buf, fresh: true });
            } else if !typed.is_empty() {
                // empezar a escribir sobre la celda la edita (como en una hoja de cálculo)
                rv.editing = Some(Editing { row: k, col: c, buf: typed, fresh: true });
            }
        }
    }
    act
}

struct CellCtx<'a> {
    view: &'a ResultView,
    n: usize,
    editable: bool,
    editing_pos: Option<(usize, usize)>,
    mod_bg: Color32,
    del_bg: Color32,
    ins_bg: Color32,
    null_col: Color32,
}

#[derive(Default)]
struct CellOut {
    start_edit: Option<(usize, usize)>,
    commit_edit: Option<(usize, usize, Option<String>)>,
    cancel_edit: bool,
    toggle_del: Option<usize>,
    new_sel: Option<(usize, usize, Modifiers)>,
    edit_buf: Option<(String, bool)>,
    edit_buf_changed: bool,
    export: Option<sqlgen::Kind>,
    view: Option<(usize, usize)>,
}

fn export_menu(ui: &mut egui::Ui, out: &mut CellOut) {
    ui.label(RichText::new("Exportar selección como").small().weak());
    for kind in [sqlgen::Kind::Insert, sqlgen::Kind::Update, sqlgen::Kind::Delete] {
        if ui.button(format!("{} (nueva pestaña)", kind.label())).clicked() {
            out.export = Some(kind);
            ui.close_menu();
        }
    }
}

fn draw_cell(ui: &mut egui::Ui, cx: &CellCtx, o: &mut CellOut, key: usize, c: usize) {
    let view = cx.view;
    let is_ins = key >= cx.n;
    let is_del = view.deleted.contains(&key);
    if cx.editing_pos == Some((key, c)) {
        if let Some((buf, fresh)) = o.edit_buf.as_mut() {
            let resp = ui.add(
                egui::TextEdit::singleline(buf)
                    .id(egui::Id::new(("cell-edit", view.uid)))
                    .desired_width(f32::INFINITY)
                    .margin(egui::vec2(2.0, 0.0)),
            );
            if *fresh {
                resp.request_focus();
                *fresh = false;
                o.edit_buf_changed = true;
            }
            if resp.changed() {
                o.edit_buf_changed = true;
            }
            if resp.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    o.cancel_edit = true;
                } else {
                    o.commit_edit = Some((key, c, Some(buf.clone())));
                }
            }
        }
        return;
    }
    let val = view.value(key, c);
    let modified = !is_ins && view.edits.contains_key(&(key, c));
    let bg = if is_del {
        Some(cx.del_bg)
    } else if is_ins {
        Some(cx.ins_bg)
    } else if modified {
        Some(cx.mod_bg)
    } else {
        None
    };
    if let Some(bg) = bg {
        ui.painter().rect_filled(ui.max_rect(), 0.0, bg);
    }
    let mut rt = match val {
        None => RichText::new("[NULL]").italics().color(cx.null_col),
        Some(s) => RichText::new(one_line(s)),
    };
    if is_del {
        rt = rt.strikethrough();
    }
    let resp = ui.add(egui::Label::new(rt).truncate().sense(Sense::click()));
    if resp.clicked() {
        o.new_sel = Some((key, c, ui.input(|i| i.modifiers)));
    }
    if resp.secondary_clicked() && !view.sel_rows.contains(&key) {
        o.new_sel = Some((key, c, Modifiers::NONE));
    }
    let binary = view.data.columns[c].binary;
    if resp.double_clicked() {
        if cx.editable && !is_del && !binary {
            o.start_edit = Some((key, c));
        } else {
            o.view = Some((key, c));
        }
    }
    resp.context_menu(|ui| {
        if ui.button("🔍 Ver contenido completo…").clicked() {
            o.view = Some((key, c));
            ui.close_menu();
        }
        if ui.button("Copiar valor").clicked() {
            ui.ctx().copy_text(val.unwrap_or("").to_string());
            ui.close_menu();
        }
        if cx.editable && !is_del {
            if ui.button("Editar").clicked() {
                o.start_edit = Some((key, c));
                ui.close_menu();
            }
            if ui.button("Establecer NULL").clicked() {
                o.commit_edit = Some((key, c, None));
                ui.close_menu();
            }
            if modified && ui.button("Restaurar valor original").clicked() {
                let orig = view.data.rows[key][c].clone();
                o.commit_edit = Some((key, c, orig));
                ui.close_menu();
            }
        }
        ui.separator();
        export_menu(ui, o);
        if cx.editable {
            ui.separator();
            if ui.button(if is_del { "Restaurar fila" } else { "Eliminar fila" }).clicked() {
                o.toggle_del = Some(key);
                ui.close_menu();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ColMeta;

    fn rv() -> ResultView {
        let col = |n: &str, num: bool| ColMeta { name: n.into(), type_name: if num { "NUMBER".into() } else { "VARCHAR2(20)".into() }, numeric: num, binary: false };
        ResultView::new(ResultData {
            sql: "select * from hr.emp".into(),
            columns: vec![col("ID", true), col("NOMBRE", false)],
            rows: vec![vec![Some("1".into()), Some("Ana".into())], vec![Some("2".into()), Some("José".into())], vec![Some("3".into()), None]],
            rowids: None,
            table: None,
            truncated: false,
            elapsed_ms: 0,
        })
    }

    #[test]
    fn export_selected_rows() {
        let mut r = rv();
        assert_eq!(r.sql_table, "hr.emp");
        r.sel_rows = [0, 2].into();
        assert_eq!(
            r.gen_sql(sqlgen::Kind::Insert, false),
            "INSERT INTO HR.EMP (ID, NOMBRE) VALUES (1, 'Ana');\nINSERT INTO HR.EMP (ID, NOMBRE) VALUES (3, NULL);\n"
        );
        r.set_pk(vec!["ID".into()]);
        assert_eq!(r.gen_sql(sqlgen::Kind::Delete, true).lines().count(), 3);
        assert_eq!(r.gen_sql(sqlgen::Kind::Update, false).lines().next().unwrap(), "UPDATE HR.EMP SET NOMBRE = 'Ana' WHERE ID = 1;");
    }
}
