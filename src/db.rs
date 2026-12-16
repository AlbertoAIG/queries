//! Conexiones Oracle. Cada entorno abierto tiene su propio hilo de trabajo con
//! una conexión ODPI-C; la interfaz nunca se bloquea esperando a la base de datos.

use crate::export::XlsxOut;
use crate::sqlsplit;
use eframe::egui;
use oracle::sql_type::{OracleType, ToSql};
use oracle::{Connection, Row, Statement};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct ColMeta {
    pub name: String,
    pub type_name: String,
    pub numeric: bool,
    pub binary: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ResultData {
    pub sql: String,
    pub columns: Vec<ColMeta>,
    pub rows: Vec<Vec<Option<String>>>,
    /// ROWID de cada fila cuando la consulta es editable.
    pub rowids: Option<Vec<String>>,
    pub table: Option<String>,
    pub truncated: bool,
    pub elapsed_ms: u128,
}

pub enum Outcome {
    Rows(ResultData),
    Affected { sql: String, kind: String, rows: u64, ms: u128 },
    Error { sql: String, msg: String },
    Output(Vec<String>),
}

/// Parámetros con nombre :o (propietario) y :t (tabla/restricción).
fn b<'a>(o: &'a String, t: &'a String) -> [(&'static str, &'a dyn ToSql); 2] {
    [("o", o as &dyn ToSql), ("t", t as &dyn ToSql)]
}

#[derive(Default, Clone, Debug)]
pub struct ColInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub comment: String,
    pub pk: bool,
}

#[derive(Default, Clone, Debug)]
pub struct ConsInfo {
    pub name: String,
    pub kind: String,
    pub columns: Vec<String>,
    pub detail: String,
    pub enabled: bool,
}

#[derive(Default, Clone, Debug)]
pub struct IdxInfo {
    pub name: String,
    pub unique: bool,
    pub kind: String,
    pub columns: Vec<String>,
}

/// Ficha de una tabla o vista.
#[derive(Default, Clone, Debug)]
pub struct TableInfo {
    pub owner: String,
    pub name: String,
    pub kind: String,
    pub comment: String,
    pub num_rows: Option<i64>,
    pub last_analyzed: Option<String>,
    pub columns: Vec<ColInfo>,
    pub constraints: Vec<ConsInfo>,
    /// (restricción, tabla, columnas)
    pub referenced_by: Vec<(String, String, Vec<String>)>,
    pub indexes: Vec<IdxInfo>,
    /// (nombre, evento, estado)
    pub triggers: Vec<(String, String, String)>,
    pub view_text: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ColDesc {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

#[derive(Debug)]
pub enum DmlOp {
    Update { rowid: String, cols: Vec<(String, Option<String>)> },
    Insert { cols: Vec<(String, Option<String>)> },
    Delete { rowid: String },
}

pub enum Req {
    Execute {
        tab: u64,
        stmts: Vec<String>,
        max_rows: usize,
        dbms_output: bool,
        replace: Option<usize>,
    },
    Apply { tab: u64, ridx: usize, table: String, ops: Vec<DmlOp> },
    Commit,
    Rollback,
    SetAutocommit(bool),
    Schemas,
    Objects(String),
    Columns(String, String),
    /// Columnas para el autocompletado de una tabla tal como se escribió ("EMP", "HR.EMP", sinónimo…)
    AcColumns(String),
    /// Columnas, claves y relaciones de estas tablas, como texto para la IA
    AiContext(Vec<String>),
    /// Ficha completa de una tabla o vista (Ctrl+clic)
    Describe(String),
    /// Contenido completo de un LOB/valor largo de un resultado
    Lob { tab: u64, uid: u64, row: usize, col: usize, sql: String, rowid: Option<String>, table: Option<String>, col_name: String },
    /// Clave primaria de una tabla (para exportar UPDATE/DELETE)
    PrimaryKey { tab: u64, uid: u64, table: String },
    Ddl { owner: String, name: String, otype: String },
    Export { sql: String, path: PathBuf },
    Disconnect,
}

pub enum Resp {
    Connected,
    ConnectFailed(String),
    Result { tab: u64, replace: Option<usize>, outcome: Outcome },
    Done { tab: u64, ms: u128 },
    Applied { tab: u64, ridx: usize, res: Result<usize, String> },
    Tx { pending: bool },
    Schemas(Vec<String>),
    Objects { owner: String, items: Vec<(String, String)> },
    Columns { owner: String, table: String, cols: Vec<ColDesc> },
    AcColumns { key: String, cols: Vec<ColDesc> },
    AiContext(String),
    PrimaryKey { tab: u64, uid: u64, cols: Vec<String> },
    Describe(Result<TableInfo, String>),
    Lob { tab: u64, uid: u64, row: usize, col: usize, data: Result<Vec<u8>, String> },
    Ddl { name: String, text: String },
    Exported { path: PathBuf, res: Result<usize, String> },
    MetaError(String),
}

pub struct DbHandle {
    tx: Sender<Req>,
    conn: Arc<Mutex<Option<Arc<Connection>>>>,
}

impl DbHandle {
    pub fn send(&self, r: Req) {
        let _ = self.tx.send(r);
    }

    /// Interrumpe la sentencia en curso (OCIBreak).
    pub fn cancel(&self) {
        if let Some(c) = self.conn.lock().unwrap().as_ref() {
            let _ = c.break_execution();
        }
    }
}

pub fn spawn(
    env: u64,
    user: String,
    pass: String,
    connect: String,
    autocommit: bool,
    out: Sender<(u64, Resp)>,
    ctx: egui::Context,
) -> DbHandle {
    let (tx, rx) = channel::<Req>();
    let shared: Arc<Mutex<Option<Arc<Connection>>>> = Arc::new(Mutex::new(None));
    let shared2 = shared.clone();
    std::thread::Builder::new()
        .name(format!("db-{env}"))
        .spawn(move || {
            let conn = match Connection::connect(&user, &pass, &connect) {
                Ok(c) => Arc::new(c),
                Err(e) => {
                    let _ = out.send((env, Resp::ConnectFailed(e.to_string())));
                    ctx.request_repaint();
                    return;
                }
            };
            for s in [
                "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS'",
                "ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF'",
                "ALTER SESSION SET NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM'",
                "ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '.,'",
            ] {
                let _ = conn.execute(s, &[]);
            }
            *shared2.lock().unwrap() = Some(conn.clone());
            let mut w = Worker {
                env,
                conn,
                autocommit,
                pending: false,
                out,
                ctx,
            };
            w.send(Resp::Connected);
            while let Ok(req) = rx.recv() {
                if let Req::Disconnect = req {
                    break;
                }
                w.handle(req);
            }
            *shared2.lock().unwrap() = None;
            let _ = w.conn.rollback();
        })
        .expect("no se pudo crear el hilo de conexión");
    DbHandle { tx, conn: shared }
}

struct Worker {
    env: u64,
    conn: Arc<Connection>,
    /// Auto-commit gestionado por la aplicación (commit tras cada DML).
    autocommit: bool,
    pending: bool,
    out: Sender<(u64, Resp)>,
    ctx: egui::Context,
}

fn e2s(e: oracle::Error) -> String {
    e.to_string()
}

fn col_meta(rs_cols: &[oracle::ColumnInfo], skip: usize) -> Vec<ColMeta> {
    rs_cols
        .iter()
        .skip(skip)
        .map(|c| {
            let t = c.oracle_type();
            ColMeta {
                name: c.name().to_string(),
                type_name: t.to_string(),
                numeric: matches!(
                    t,
                    OracleType::Number(_, _)
                        | OracleType::Float(_)
                        | OracleType::BinaryFloat
                        | OracleType::BinaryDouble
                ),
                binary: matches!(t, OracleType::BLOB | OracleType::BFILE | OracleType::LongRaw),
            }
        })
        .collect()
}

fn row_values(row: &Row, cols: &[ColMeta], skip: usize) -> Vec<Option<String>> {
    cols.iter()
        .enumerate()
        .map(|(i, c)| {
            if c.binary {
                return Some(format!("<{}>", c.type_name));
            }
            match row.get::<usize, Option<String>>(i + skip) {
                Ok(v) => v,
                Err(e) => Some(format!("<error: {e}>")),
            }
        })
        .collect()
}

impl Worker {
    fn send(&self, r: Resp) {
        let _ = self.out.send((self.env, r));
        self.ctx.request_repaint();
    }

    fn tx_state(&self) {
        self.send(Resp::Tx { pending: self.pending });
    }

    fn handle(&mut self, req: Req) {
        match req {
            Req::Execute { tab, stmts, max_rows, dbms_output, replace } => {
                self.execute(tab, stmts, max_rows, dbms_output, replace)
            }
            Req::Apply { tab, ridx, table, ops } => {
                let res = self.apply(&table, &ops);
                self.send(Resp::Applied { tab, ridx, res });
                self.tx_state();
            }
            Req::Commit => {
                match self.conn.commit() {
                    Ok(()) => self.pending = false,
                    Err(e) => self.send(Resp::MetaError(format!("COMMIT: {e}"))),
                }
                self.tx_state();
            }
            Req::Rollback => {
                match self.conn.rollback() {
                    Ok(()) => self.pending = false,
                    Err(e) => self.send(Resp::MetaError(format!("ROLLBACK: {e}"))),
                }
                self.tx_state();
            }
            Req::SetAutocommit(a) => {
                self.autocommit = a;
                if a && self.pending {
                    // Igual que DBeaver: al activar auto-commit se confirma lo pendiente.
                    if self.conn.commit().is_ok() {
                        self.pending = false;
                    }
                }
                self.tx_state();
            }
            Req::Schemas => {
                let r = self
                    .conn
                    .query_as::<String>(
                        "SELECT username FROM all_users ORDER BY CASE WHEN username = USER THEN 0 ELSE 1 END, username",
                        &[],
                    )
                    .and_then(|rs| rs.collect::<Result<Vec<_>, _>>());
                match r {
                    Ok(v) => self.send(Resp::Schemas(v)),
                    Err(e) => self.send(Resp::MetaError(e.to_string())),
                }
            }
            Req::Objects(owner) => {
                let r = self
                    .conn
                    .query_as::<(String, String)>(
                        "SELECT object_name, object_type FROM all_objects WHERE owner = :1 \
                         AND object_type IN ('TABLE','VIEW','MATERIALIZED VIEW','SEQUENCE','PROCEDURE','FUNCTION','PACKAGE','TRIGGER','SYNONYM','TYPE') \
                         AND object_name NOT LIKE 'BIN$%' ORDER BY object_type, object_name",
                        &[&owner],
                    )
                    .and_then(|rs| rs.collect::<Result<Vec<_>, _>>());
                match r {
                    Ok(items) => self.send(Resp::Objects { owner, items }),
                    Err(e) => self.send(Resp::MetaError(e.to_string())),
                }
            }
            Req::AcColumns(key) => {
                let cols = self.resolve(&key).and_then(|(o, t)| self.columns(&o, &t).ok()).unwrap_or_default();
                self.send(Resp::AcColumns { key, cols });
            }
            Req::Describe(name) => {
                let r = self.describe(&crate::complete::norm_key(&name));
                self.send(Resp::Describe(r));
            }
            Req::Lob { tab, uid, row, col, sql, rowid, table, col_name } => {
                let data = self.lob(row, col, &sql, rowid.as_deref(), table.as_deref(), &col_name);
                self.send(Resp::Lob { tab, uid, row, col, data });
            }
            Req::PrimaryKey { tab, uid, table } => {
                let key = crate::complete::norm_key(&table);
                let cols = self
                    .resolve(&key)
                    .and_then(|(o, t)| {
                        self.conn
                            .query_as_named::<String>(
                                "SELECT cc.column_name FROM all_constraints c \
                                 JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
                                 WHERE c.constraint_type = 'P' AND c.owner = :o AND c.table_name = :t ORDER BY cc.position",
                                &[("o", &o), ("t", &t)],
                            )
                            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
                            .ok()
                    })
                    .unwrap_or_default();
                self.send(Resp::PrimaryKey { tab, uid, cols });
            }
            Req::AiContext(tables) => {
                let text = self.ai_context(&tables);
                self.send(Resp::AiContext(text));
            }
            Req::Columns(owner, table) => match self.columns(&owner, &table) {
                Ok(cols) => self.send(Resp::Columns { owner, table, cols }),
                Err(e) => self.send(Resp::MetaError(e)),
            },
            Req::Ddl { owner, name, otype } => {
                let t = otype.replace(' ', "_");
                let r = self.conn.query_row_as::<String>(
                    "SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM dual",
                    &[&t, &name, &owner],
                );
                match r {
                    Ok(text) => self.send(Resp::Ddl {
                        name: format!("{owner}.{name}"),
                        text: text.trim().to_string(),
                    }),
                    Err(e) => self.send(Resp::MetaError(format!("DDL {owner}.{name}: {e}"))),
                }
            }
            Req::Export { sql, path } => {
                let res = self.export(&sql, &path);
                self.send(Resp::Exported { path, res });
            }
            Req::Disconnect => {}
        }
    }

    /// Busca a qué tabla real se refiere un nombre: esquema propio, sinónimo
    /// privado, sinónimo público o cualquier esquema visible.
    fn resolve(&self, key: &str) -> Option<(String, String)> {
        if let Some((o, t)) = key.split_once('.') {
            return Some((o.to_string(), t.to_string()));
        }
        let sql = "SELECT owner, name FROM ( \
              SELECT owner, table_name name, 1 pri FROM all_tab_columns WHERE owner = USER AND table_name = :n AND column_id = 1 \
              UNION ALL SELECT table_owner, table_name, 2 FROM all_synonyms WHERE owner = USER AND synonym_name = :n \
              UNION ALL SELECT table_owner, table_name, 3 FROM all_synonyms WHERE owner = 'PUBLIC' AND synonym_name = :n \
              UNION ALL SELECT owner, table_name, 4 FROM all_tab_columns WHERE table_name = :n AND column_id = 1 \
              ORDER BY 3 \
            ) WHERE ROWNUM = 1";
        self.conn
            .query_row_as_named::<(String, String)>(sql, &[("n", &key)])
            .ok()
    }

    /// Lee el valor completo (BLOB, CLOB…) de una celda: por ROWID si se
    /// conoce; si no, repitiendo la consulta hasta la fila indicada.
    fn lob(&self, row: usize, col: usize, sql: &str, rowid: Option<&str>, table: Option<&str>, col_name: &str) -> Result<Vec<u8>, String> {
        let get = |r: &Row, i: usize| -> Result<Vec<u8>, String> {
            match r.get::<usize, Option<Vec<u8>>>(i) {
                Ok(v) => Ok(v.unwrap_or_default()),
                Err(_) => r.get::<usize, Option<String>>(i).map(|v| v.unwrap_or_default().into_bytes()).map_err(e2s),
            }
        };
        if let (Some(rid), Some(t)) = (rowid, table) {
            let q = format!("SELECT {} FROM {t} WHERE ROWID = CHARTOROWID(:1)", crate::sqlgen::ident(col_name));
            let r = self.conn.query_row(&q, &[&rid]).map_err(e2s)?;
            return get(&r, 0);
        }
        let rs = self.conn.query(sql, &[]).map_err(e2s)?;
        for (i, r) in rs.enumerate() {
            if i == row {
                let r = r.map_err(e2s)?;
                return get(&r, col);
            }
        }
        Err("La fila ya no está en el resultado de la consulta".into())
    }

    fn describe(&self, key: &str) -> Result<TableInfo, String> {
        let (owner, name) = self.resolve(key).ok_or_else(|| format!("No se encuentra la tabla o vista {key}"))?;
        let mut info = TableInfo { owner: owner.clone(), name: name.clone(), ..Default::default() };
        info.kind = self
            .conn
            .query_row_as_named::<String>(
                "SELECT object_type FROM all_objects WHERE owner = :o AND object_name = :t \
                 AND object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') AND ROWNUM = 1",
                &b(&owner, &name),
            )
            .unwrap_or_else(|_| "TABLE".into());
        info.comment = self
            .conn
            .query_row_as_named::<Option<String>>("SELECT comments FROM all_tab_comments WHERE owner = :o AND table_name = :t", &b(&owner, &name))
            .ok()
            .flatten()
            .unwrap_or_default();
        if let Ok((rows, analyzed)) = self.conn.query_row_as_named::<(Option<i64>, Option<String>)>(
            "SELECT num_rows, TO_CHAR(last_analyzed, 'YYYY-MM-DD HH24:MI') FROM all_tables WHERE owner = :o AND table_name = :t",
            &b(&owner, &name),
        ) {
            info.num_rows = rows;
            info.last_analyzed = analyzed;
        }
        // columnas (data_default es LONG: consulta sin JOIN)
        type ColRow = (String, String, Option<i64>, Option<i64>, Option<i64>, String, Option<String>);
        let cols = self
            .conn
            .query_as_named::<ColRow>(
                "SELECT column_name, data_type, char_length, data_precision, data_scale, nullable, data_default \
                 FROM all_tab_columns WHERE owner = :o AND table_name = :t ORDER BY column_id",
                &b(&owner, &name),
            )
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
            .map_err(e2s)?;
        let comments: Vec<(String, Option<String>)> = self
            .conn
            .query_as_named::<(String, Option<String>)>("SELECT column_name, comments FROM all_col_comments WHERE owner = :o AND table_name = :t", &b(&owner, &name))
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default();
        for (cn, dt, len, prec, scale, nullable, def) in cols {
            let data_type = match (dt.as_str(), len, prec, scale) {
                ("NUMBER", _, Some(p), Some(s)) if s > 0 => format!("NUMBER({p},{s})"),
                ("NUMBER", _, Some(p), _) => format!("NUMBER({p})"),
                (t, Some(l), _, _) if l > 0 && (t.contains("CHAR") || t == "RAW") => format!("{t}({l})"),
                _ => dt.clone(),
            };
            let comment = comments.iter().find(|c| c.0 == cn).and_then(|c| c.1.clone()).unwrap_or_default();
            info.columns.push(ColInfo {
                name: cn,
                data_type,
                nullable: nullable == "Y",
                default: def.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
                comment,
                pk: false,
            });
        }
        // restricciones (search_condition es LONG: sin JOIN)
        type ConsRow = (String, String, Option<String>, Option<String>, Option<String>, Option<String>);
        let cons = self
            .conn
            .query_as_named::<ConsRow>(
                "SELECT constraint_name, constraint_type, search_condition, r_owner, r_constraint_name, status \
                 FROM all_constraints WHERE owner = :o AND table_name = :t ORDER BY constraint_type, constraint_name",
                &b(&owner, &name),
            )
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default();
        let cc: Vec<(String, String)> = self
            .conn
            .query_as_named::<(String, String)>(
                "SELECT constraint_name, column_name FROM all_cons_columns WHERE owner = :o AND table_name = :t ORDER BY constraint_name, position",
                &b(&owner, &name),
            )
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default();
        let cols_of = |cn: &str| cc.iter().filter(|x| x.0 == cn).map(|x| x.1.clone()).collect::<Vec<_>>();
        for (cn, ty, cond, r_owner, r_cons, status) in cons {
            let cond = cond.unwrap_or_default();
            // los NOT NULL generados por el sistema ya se ven en las columnas
            if ty == "C" && cn.starts_with("SYS_C") && cond.trim_end().ends_with("IS NOT NULL") {
                continue;
            }
            let columns = cols_of(&cn);
            if ty == "P" {
                for c in &mut info.columns {
                    if columns.contains(&c.name) {
                        c.pk = true;
                    }
                }
            }
            let mut detail = String::new();
            if ty == "R" {
                if let (Some(ro), Some(rc)) = (r_owner, r_cons) {
                    let refd: Vec<(String, String)> = self
                        .conn
                        .query_as_named::<(String, String)>(
                            "SELECT table_name, column_name FROM all_cons_columns WHERE owner = :o AND constraint_name = :t ORDER BY position",
                            &b(&ro, &rc),
                        )
                        .and_then(|r| r.collect::<Result<Vec<_>, _>>())
                        .unwrap_or_default();
                    if let Some(t) = refd.first() {
                        detail = format!("{ro}.{}({})", t.0, refd.iter().map(|x| x.1.clone()).collect::<Vec<_>>().join(", "));
                    }
                }
            } else if ty == "C" {
                detail = cond;
            }
            let kind = match ty.as_str() {
                "P" => "Clave primaria",
                "U" => "Única",
                "R" => "Clave ajena (FK)",
                "C" => "Check",
                "V" => "Check de vista",
                "O" => "Sólo lectura",
                _ => "Otra",
            };
            info.constraints.push(ConsInfo { name: cn, kind: kind.into(), columns, detail, enabled: status.as_deref() != Some("DISABLED") });
        }
        // FKs de otras tablas que apuntan a ésta
        type RefRow = (String, String, String, String);
        if let Ok(v) = self
            .conn
            .query_as_named::<RefRow>(
                "SELECT c.owner, c.table_name, c.constraint_name, cc.column_name FROM all_constraints c \
                 JOIN all_constraints r ON r.owner = c.r_owner AND r.constraint_name = c.r_constraint_name \
                 JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
                 WHERE c.constraint_type = 'R' AND r.owner = :o AND r.table_name = :t ORDER BY c.owner, c.table_name, c.constraint_name, cc.position",
                &b(&owner, &name),
            )
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
        {
            for (o, t, cn, col) in v {
                match info.referenced_by.iter_mut().find(|x| x.0 == cn && x.1 == format!("{o}.{t}")) {
                    Some(x) => x.2.push(col),
                    None => info.referenced_by.push((cn, format!("{o}.{t}"), vec![col])),
                }
            }
        }
        // índices
        type IdxRow = (String, String, String, String);
        if let Ok(v) = self
            .conn
            .query_as_named::<IdxRow>(
                "SELECT i.index_name, i.uniqueness, i.index_type, ic.column_name FROM all_indexes i \
                 JOIN all_ind_columns ic ON ic.index_owner = i.owner AND ic.index_name = i.index_name \
                 WHERE i.table_owner = :o AND i.table_name = :t ORDER BY i.index_name, ic.column_position",
                &b(&owner, &name),
            )
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
        {
            for (n, u, ty, col) in v {
                match info.indexes.iter_mut().find(|x| x.name == n) {
                    Some(x) => x.columns.push(col),
                    None => info.indexes.push(IdxInfo { name: n, unique: u == "UNIQUE", kind: ty, columns: vec![col] }),
                }
            }
        }
        // triggers
        info.triggers = self
            .conn
            .query_as_named::<(String, String, String)>(
                "SELECT trigger_name, triggering_event, status FROM all_triggers WHERE table_owner = :o AND table_name = :t ORDER BY trigger_name",
                &b(&owner, &name),
            )
            .and_then(|r| r.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default();
        if info.kind == "VIEW" {
            info.view_text = self
                .conn
                .query_row_as_named::<Option<String>>("SELECT text FROM all_views WHERE owner = :o AND view_name = :t", &b(&owner, &name))
                .ok()
                .flatten();
        }
        Ok(info)
    }

    /// Describe tablas para la IA: columnas, PK, FKs salientes y entrantes.
    /// Las tablas a las que apuntan las FKs se añaden (sólo columnas).
    fn ai_context(&self, names: &[String]) -> String {
        let mut out = String::new();
        let mut done: HashSet<(String, String)> = HashSet::new();
        let mut related: Vec<(String, String)> = Vec::new();
        let fk_sql = "SELECT c.constraint_name, c.owner, c.table_name, cc.column_name, r.owner, r.table_name, rc.column_name \
            FROM all_constraints c \
            JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
            JOIN all_constraints r ON r.owner = c.r_owner AND r.constraint_name = c.r_constraint_name \
            JOIN all_cons_columns rc ON rc.owner = r.owner AND rc.constraint_name = r.constraint_name AND rc.position = cc.position \
            WHERE c.constraint_type = 'R' AND ((c.owner = :o AND c.table_name = :t) OR (r.owner = :o AND r.table_name = :t)) \
            ORDER BY c.constraint_name, cc.position";
        let pk_sql = "SELECT cc.column_name FROM all_constraints c \
            JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name \
            WHERE c.constraint_type = 'P' AND c.owner = :o AND c.table_name = :t ORDER BY cc.position";
        let cols_line = |o: &str, t: &str, cols: &[ColDesc]| {
            let c: Vec<String> = cols
                .iter()
                .map(|c| format!("{} {}{}", c.name, c.data_type, if c.nullable { "" } else { " NOT NULL" }))
                .collect();
            format!("{o}.{t} ({})\n", c.join(", "))
        };
        for name in names.iter().take(30) {
            let Some((o, t)) = self.resolve(name) else { continue };
            if !done.insert((o.clone(), t.clone())) {
                continue;
            }
            let Ok(cols) = self.columns(&o, &t) else { continue };
            if cols.is_empty() {
                continue;
            }
            out.push_str(&cols_line(&o, &t, &cols));
            if let Ok(pk) = self
                .conn
                .query_as_named::<String>(pk_sql, &[("o", &o), ("t", &t)])
                .and_then(|r| r.collect::<Result<Vec<_>, _>>())
            {
                if !pk.is_empty() {
                    out.push_str(&format!("  PK: {}\n", pk.join(", ")));
                }
            }
            type Fk = (String, String, String, String, String, String, String);
            if let Ok(fks) = self
                .conn
                .query_as_named::<Fk>(fk_sql, &[("o", &o), ("t", &t)])
                .and_then(|r| r.collect::<Result<Vec<Fk>, _>>())
            {
                // agrupar columnas por restricción
                let mut groups: Vec<(String, Fk, Vec<String>, Vec<String>)> = Vec::new();
                for f in fks {
                    match groups.iter_mut().find(|g| g.0 == f.0) {
                        Some(g) => {
                            g.2.push(f.3.clone());
                            g.3.push(f.6.clone());
                        }
                        None => groups.push((f.0.clone(), f.clone(), vec![f.3.clone()], vec![f.6.clone()])),
                    }
                }
                for (cn, f, src, dst) in groups.iter().take(40) {
                    let outgoing = f.1 == o && f.2 == t;
                    out.push_str(&format!(
                        "  {} {cn}: {}.{}({}) -> {}.{}({})\n",
                        if outgoing { "FK" } else { "referenciada por" },
                        f.1, f.2, src.join(", "), f.4, f.5, dst.join(", ")
                    ));
                    let other = if outgoing { (f.4.clone(), f.5.clone()) } else { (f.1.clone(), f.2.clone()) };
                    if !related.contains(&other) {
                        related.push(other);
                    }
                }
            }
        }
        let mut extra = String::new();
        for (o, t) in related.into_iter().take(20) {
            if done.contains(&(o.clone(), t.clone())) {
                continue;
            }
            if let Ok(cols) = self.columns(&o, &t) {
                extra.push_str(&cols_line(&o, &t, &cols));
            }
        }
        if !extra.is_empty() {
            out.push_str("Tablas relacionadas:\n");
            out.push_str(&extra);
        }
        out
    }

    fn columns(&self, owner: &str, table: &str) -> Result<Vec<ColDesc>, String> {
        let v = self
            .conn
            .query_as::<(String, String, Option<i64>, Option<i64>, Option<i64>, String)>(
                "SELECT column_name, data_type, char_length, data_precision, data_scale, nullable \
                 FROM all_tab_columns WHERE owner = :1 AND table_name = :2 ORDER BY column_id",
                &[&owner, &table],
            )
            .and_then(|rs| rs.collect::<Result<Vec<_>, _>>())
            .map_err(e2s)?;
        Ok(v.into_iter()
            .map(|(name, dt, len, prec, scale, nullable)| {
                let data_type = match (dt.as_str(), len, prec, scale) {
                    ("NUMBER", _, Some(p), Some(s)) if s > 0 => format!("NUMBER({p},{s})"),
                    ("NUMBER", _, Some(p), _) => format!("NUMBER({p})"),
                    (t, Some(l), _, _) if l > 0 && (t.contains("CHAR") || t == "RAW") => format!("{t}({l})"),
                    _ => dt.clone(),
                };
                ColDesc { name, data_type, nullable: nullable == "Y" }
            })
            .collect())
    }

    fn execute(
        &mut self,
        tab: u64,
        stmts: Vec<String>,
        max_rows: usize,
        dbms: bool,
        replace: Option<usize>,
    ) {
        let t0 = Instant::now();
        if dbms {
            let _ = self.conn.execute("BEGIN DBMS_OUTPUT.ENABLE(NULL); END;", &[]);
        }
        for sql in &stmts {
            let outcome = self.run_one(sql, max_rows);
            let failed = matches!(outcome, Outcome::Error { .. });
            self.send(Resp::Result { tab, replace, outcome });
            if dbms {
                let lines = self.dbms_lines();
                if !lines.is_empty() {
                    self.send(Resp::Result { tab, replace: None, outcome: Outcome::Output(lines) });
                }
            }
            if failed {
                break; // detener el script al primer error
            }
        }
        self.tx_state();
        self.send(Resp::Done { tab, ms: t0.elapsed().as_millis() });
    }

    fn run_one(&mut self, sql: &str, max_rows: usize) -> Outcome {
        let t0 = Instant::now();
        if sqlsplit::is_select_like(sql) {
            if let Some(ed) = sqlsplit::editable_target(sql) {
                if let Ok(mut d) = self.fetch(&ed.rewritten, max_rows, true) {
                    d.sql = sql.to_string();
                    d.table = Some(ed.table);
                    d.elapsed_ms = t0.elapsed().as_millis();
                    return Outcome::Rows(d);
                }
            }
        }
        let mut stmt = match self.conn.statement(sql).fetch_array_size(256).build() {
            Ok(s) => s,
            Err(e) => return Outcome::Error { sql: sql.to_string(), msg: e.to_string() },
        };
        if stmt.is_query() {
            return match Self::fetch_stmt(&mut stmt, max_rows, false) {
                Ok(mut d) => {
                    d.sql = sql.to_string();
                    d.elapsed_ms = t0.elapsed().as_millis();
                    Outcome::Rows(d)
                }
                Err(e) => Outcome::Error { sql: sql.to_string(), msg: e.to_string() },
            };
        }
        let kind = if stmt.is_dml() {
            "DML"
        } else if stmt.is_plsql() {
            "PL/SQL"
        } else if stmt.is_ddl() {
            "DDL"
        } else {
            "OK"
        };
        match stmt.execute(&[]) {
            Ok(()) => {
                let rows = if kind == "DML" { stmt.row_count().unwrap_or(0) } else { 0 };
                if kind == "DML" || kind == "PL/SQL" {
                    if self.autocommit {
                        let _ = self.conn.commit();
                    } else {
                        self.pending = true;
                    }
                }
                Outcome::Affected {
                    sql: sql.to_string(),
                    kind: kind.to_string(),
                    rows,
                    ms: t0.elapsed().as_millis(),
                }
            }
            Err(e) => {
                let mut msg = e.to_string();
                // Errores de compilación PL/SQL: mostrar USER_ERRORS
                if msg.contains("24344") {
                    if let Some(name) = sqlsplit::plsql_object_name(sql) {
                        if let Ok(rs) = self.conn.query_as::<(i64, i64, String)>(
                            "SELECT line, position, text FROM user_errors WHERE name = :1 ORDER BY sequence",
                            &[&name],
                        ) {
                            for (l, p, t) in rs.flatten() {
                                msg.push_str(&format!("\n  línea {l}, col {p}: {}", t.trim()));
                            }
                        }
                    }
                }
                Outcome::Error { sql: sql.to_string(), msg }
            }
        }
    }

    fn fetch(&self, sql: &str, max_rows: usize, has_rid: bool) -> Result<ResultData, oracle::Error> {
        let mut stmt = self.conn.statement(sql).fetch_array_size(256).build()?;
        Self::fetch_stmt(&mut stmt, max_rows, has_rid)
    }

    fn fetch_stmt(stmt: &mut Statement, max_rows: usize, has_rid: bool) -> Result<ResultData, oracle::Error> {
        let rs = stmt.query(&[])?;
        let skip = usize::from(has_rid);
        let columns = col_meta(rs.column_info(), skip);
        let mut rows = Vec::new();
        let mut rowids = Vec::new();
        let mut truncated = false;
        for row in rs {
            if rows.len() >= max_rows {
                truncated = true;
                break;
            }
            let row = row?;
            if has_rid {
                rowids.push(row.get::<usize, String>(0)?);
            }
            rows.push(row_values(&row, &columns, skip));
        }
        Ok(ResultData {
            sql: String::new(),
            columns,
            rows,
            rowids: if has_rid { Some(rowids) } else { None },
            table: None,
            truncated,
            elapsed_ms: 0,
        })
    }

    fn dbms_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(mut stmt) = self.conn.statement("BEGIN DBMS_OUTPUT.GET_LINE(:1, :2); END;").build() else {
            return out;
        };
        for _ in 0..100_000 {
            if stmt
                .execute(&[&OracleType::Varchar2(32767), &OracleType::Number(0, 0)])
                .is_err()
            {
                break;
            }
            let status: i32 = stmt.bind_value(2).unwrap_or(1);
            if status != 0 {
                break;
            }
            let line: Option<String> = stmt.bind_value(1).unwrap_or(None);
            out.push(line.unwrap_or_default());
        }
        out
    }

    fn apply(&mut self, table: &str, ops: &[DmlOp]) -> Result<usize, String> {
        self.conn.execute("SAVEPOINT queries_edit", &[]).map_err(e2s)?;
        let run = |sql: &str, params: &[Option<String>], expect_one: bool| -> Result<(), String> {
            let refs: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
            let stmt = self.conn.execute(sql, &refs).map_err(e2s)?;
            if expect_one && stmt.row_count().unwrap_or(0) != 1 {
                return Err(format!(
                    "La fila ya no existe o ha cambiado (filas afectadas ≠ 1):\n{sql}"
                ));
            }
            Ok(())
        };
        let mut n = 0;
        for op in ops {
            let r = match op {
                DmlOp::Update { rowid, cols } => {
                    let sets: Vec<String> = cols
                        .iter()
                        .enumerate()
                        .map(|(i, (c, _))| format!("\"{}\" = :{}", c, i + 1))
                        .collect();
                    let sql = format!(
                        "UPDATE {table} SET {} WHERE ROWID = CHARTOROWID(:{})",
                        sets.join(", "),
                        cols.len() + 1
                    );
                    let mut p: Vec<Option<String>> = cols.iter().map(|(_, v)| v.clone()).collect();
                    p.push(Some(rowid.clone()));
                    run(&sql, &p, true)
                }
                DmlOp::Insert { cols } => {
                    if cols.is_empty() {
                        continue;
                    }
                    let names: Vec<String> = cols.iter().map(|(c, _)| format!("\"{c}\"")).collect();
                    let binds: Vec<String> = (1..=cols.len()).map(|i| format!(":{i}")).collect();
                    let sql = format!(
                        "INSERT INTO {table} ({}) VALUES ({})",
                        names.join(", "),
                        binds.join(", ")
                    );
                    let p: Vec<Option<String>> = cols.iter().map(|(_, v)| v.clone()).collect();
                    run(&sql, &p, false)
                }
                DmlOp::Delete { rowid } => run(
                    &format!("DELETE FROM {table} WHERE ROWID = CHARTOROWID(:1)"),
                    &[Some(rowid.clone())],
                    true,
                ),
            };
            if let Err(e) = r {
                let _ = self.conn.execute("ROLLBACK TO SAVEPOINT queries_edit", &[]);
                return Err(e);
            }
            n += 1;
        }
        if self.autocommit {
            self.conn.commit().map_err(e2s)?;
        } else {
            self.pending = true;
        }
        Ok(n)
    }

    fn export(&self, sql: &str, path: &std::path::Path) -> Result<usize, String> {
        let mut stmt = self.conn.statement(sql).fetch_array_size(1000).build().map_err(e2s)?;
        let rs = stmt.query(&[]).map_err(e2s)?;
        let cols = col_meta(rs.column_info(), 0);
        let mut x = XlsxOut::new(&cols)?;
        for row in rs {
            let row = row.map_err(e2s)?;
            x.push(&row_values(&row, &cols, 0))?;
            if x.rows >= 1_048_575 {
                break;
            }
        }
        x.save(path)
    }
}
