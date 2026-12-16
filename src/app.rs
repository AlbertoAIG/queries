//! Ventana principal: menú, pestañas, panel lateral (BD / ficheros SQL),
//! panel de IA, ajustes y gestión de entornos.

use crate::config::{self, AiProfile, AiProvider, Config, EnvProfile, Session, SessionTab};
use crate::db::{self, ColDesc, DbHandle, Outcome, Req, Resp};
use crate::editor::{self, EditorTab, LogKind};
use crate::highlight;
use crate::grid::{self, GridAction, ResultView};
use crate::{ai, export, sqlsplit, tns, viewers};
use eframe::egui::{self, Color32, Key, KeyboardShortcut, Modifiers, RichText};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum LeftTab {
    Db,
    Files,
}

#[derive(Clone, Copy, PartialEq)]
pub enum RunMode {
    /// Sentencia bajo el cursor / selección, en la pestaña de resultados actual
    Statement,
    /// Igual, pero en una pestaña de resultados nueva
    NewTab,
    Script,
}

/// Dónde dejar los resultados de una ejecución.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Current,
    Append,
    Clear,
}

#[derive(Clone, Copy, PartialEq)]
enum AiKind {
    Free,
    Explain,
    Optimize,
    FixError,
}

enum Action {
    Run(u64, RunMode),
    RunStmts(u64, Vec<String>, Target),
    AcNeed(u64, Vec<crate::complete::Need>),
    Cancel(u64),
    Commit(u64),
    Rollback(u64),
    SetAutocommit(u64, bool),
    SetTabEnv(u64, Option<u64>),
    Grid(u64, usize, GridAction),
    /// Vuelve a ejecutar la sentencia del resultado seleccionado
    Reload(u64),
    OpenPath(PathBuf),
    OpenDialog,
    NewTab { env: Option<u64>, text: String, title: Option<String>, run: bool },
    CloseTab(u64),
    ForceCloseTab(u64),
    Save(u64),
    SaveAs(u64),
    Connect(u64),
    Disconnect(u64),
    LoadSchemas(u64),
    LoadObjects(u64, String),
    LoadColumns(u64, String, String),
    Ddl(u64, String, String, String),
    /// Ficha de una tabla/vista (Ctrl+clic)
    Describe(u64, String),
    InsertText(String),
    Ai(AiKind),
    RefreshFiles,
    ReloadTns,
}

enum ConnStatus {
    Connecting,
    Connected,
    Failed(String),
}

struct ConnState {
    handle: DbHandle,
    status: ConnStatus,
    autocommit: bool,
    pending: bool,
}

#[derive(Default)]
struct NavState {
    schemas: Option<Vec<String>>,
    objects: HashMap<String, Vec<(String, String)>>,
    columns: HashMap<(String, String), Vec<ColDesc>>,
    /// columnas para autocompletado, por nombre normalizado ("EMP", "HR.EMP")
    ac_cols: HashMap<String, Vec<ColDesc>>,
    requested: HashSet<String>,
}

struct PwPrompt {
    env: u64,
    pw: String,
    then: Option<Action>,
}

struct AiState {
    msgs: Vec<(String, String)>,
    input: String,
    busy: bool,
    rx: Option<Receiver<Result<String, String>>>,
    include_sql: bool,
    /// Petición esperando el contexto de tablas de la base de datos
    pending: Option<(crate::config::AiProfile, String)>,
}

struct Toast {
    text: String,
    err: bool,
    at: Instant,
}

pub struct App {
    cfg: Config,
    /// Texto del campo "Límite" de la barra del editor
    limit_buf: String,
    tns: Vec<tns::TnsEntry>,
    tns_err: Option<String>,
    tabs: Vec<EditorTab>,
    active: usize,
    next_id: u64,
    conns: HashMap<u64, ConnState>,
    nav: HashMap<u64, NavState>,
    tx: Sender<(u64, Resp)>,
    rx: Receiver<(u64, Resp)>,
    ctx: egui::Context,
    left_tab: LeftTab,
    files: Vec<(String, PathBuf)>,
    file_filter: String,
    nav_filter: String,
    show_settings: bool,
    table_wins: Vec<viewers::TableWin>,
    lob_wins: Vec<viewers::LobWin>,
    show_envs: bool,
    env_sel: usize,
    pw_prompt: Option<PwPrompt>,
    /// Fichero pendiente de confirmar su eliminación
    confirm_delete: Option<PathBuf>,
    /// Pestaña que se está arrastrando para reordenarla
    drag_tab: Option<usize>,
    session_pw: HashMap<u64, String>,
    toasts: Vec<Toast>,
    confirm_close_tab: Option<u64>,
    confirm_exit: bool,
    allow_exit: bool,
    ai: AiState,
    actions: Vec<Action>,
    last_session_save: Instant,
    session_dirty: bool,
    applied_theme: Option<(bool, u32)>,
}

fn color(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = config::load();
        let (tx, rx) = channel();
        let mut app = App {
            cfg,
            tns: Vec::new(),
            tns_err: None,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            conns: HashMap::new(),
            nav: HashMap::new(),
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            left_tab: LeftTab::Db,
            files: Vec::new(),
            file_filter: String::new(),
            nav_filter: String::new(),
            limit_buf: String::new(),
            show_settings: false,
            table_wins: Vec::new(),
            lob_wins: Vec::new(),
            show_envs: false,
            env_sel: 0,
            pw_prompt: None,
            confirm_delete: None,
            drag_tab: None,
            session_pw: HashMap::new(),
            toasts: Vec::new(),
            confirm_close_tab: None,
            confirm_exit: false,
            allow_exit: false,
            ai: AiState { msgs: Vec::new(), input: String::new(), busy: false, rx: None, include_sql: true, pending: None },
            actions: Vec::new(),
            last_session_save: Instant::now(),
            session_dirty: false,
            applied_theme: None,
        };
        app.limit_buf = app.cfg.max_rows.map(|n| n.to_string()).unwrap_or_default();
        app.apply_oracle_env();
        app.reload_tns();
        app.refresh_files();
        app.restore_session();
        if std::env::var("QUERIES_DEMO").is_ok() {
            app.load_demo();
        } else if app.cfg.envs.is_empty() {
            app.show_envs = true;
        }
        app
    }

    /// Datos de prueba sin base de datos (variable de entorno QUERIES_DEMO=1).
    fn load_demo(&mut self) {
        use crate::db::{ColMeta, ResultData};
        let id = self.new_id();
        let mut tab = EditorTab::new(
            id,
            "Demo".into(),
            "SELECT * FROM emp\n\nSELECT e.ENAME, d.DNAME\nFROM emp e JOIN dept d ON d.DEPTNO = e.DEPTNO\n\nUPDATE emp SET sal = sal * 1.1 WHERE deptno = 10\n".into(),
            None,
        );
        let col = |n: &str, num: bool| ColMeta { name: n.into(), type_name: if num { "NUMBER".into() } else { "VARCHAR2(30)".into() }, numeric: num, binary: false };
        let names = ["KING", "BLAKE", "CLARK", "JONES", "SCOTT", "FORD", "SMITH", "ALLEN", "WARD", "MARTIN"];
        let rows: Vec<Vec<Option<String>>> = names
            .iter()
            .enumerate()
            .map(|(i, n)| vec![Some((7000 + i * 11).to_string()), Some(n.to_string()), Some(format!("{}", 1000 + i * 250)), if i % 3 == 0 { None } else { Some("10".into()) }])
            .collect();
        let data = ResultData {
            sql: "SELECT * FROM emp".into(),
            columns: vec![col("EMPNO", true), col("ENAME", false), col("SAL", true), col("DEPTNO", true)],
            rowids: Some((0..rows.len()).map(|i| format!("AAAR{i}")).collect()),
            rows,
            table: Some("emp".into()),
            truncated: false,
            elapsed_ms: 3,
        };
        tab.results.push(ResultView::new(data));
        tab.result_sel = Some(0);
        // metadatos falsos para probar el autocompletado
        let demo_env = u64::MAX;
        tab.env = Some(demo_env);
        let cd = |n: &str, t: &str| ColDesc { name: n.into(), data_type: t.into(), nullable: true };
        let nav = self.nav.entry(demo_env).or_default();
        nav.schemas = Some(vec!["HR".into(), "SCOTT".into()]);
        nav.objects.insert(String::new(), vec![("EMP".into(), "TABLE".into()), ("DEPT".into(), "TABLE".into()), ("EMP_HIST".into(), "VIEW".into())]);
        nav.ac_cols.insert("EMP".into(), vec![cd("EMPNO", "NUMBER(4)"), cd("ENAME", "VARCHAR2(10)"), cd("JOB", "VARCHAR2(9)"), cd("SAL", "NUMBER(7,2)"), cd("DEPTNO", "NUMBER(2)")]);
        nav.ac_cols.insert("DEPT".into(), vec![cd("DEPTNO", "NUMBER(2)"), cd("DNAME", "VARCHAR2(14)"), cd("LOC", "VARCHAR2(13)")]);
        self.tabs.insert(0, tab);
        self.active = 0;
    }

    // ------------------------------------------------------------------ util

    fn toast(&mut self, text: impl Into<String>, err: bool) {
        self.toasts.push(Toast { text: text.into(), err, at: Instant::now() });
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut EditorTab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn env(&self, id: u64) -> Option<&EnvProfile> {
        self.cfg.envs.iter().find(|e| e.id == id)
    }

    fn apply_oracle_env(&self) {
        // El cliente Oracle (oci.dll de 32 bits) se carga al primer intento de conexión.
        if !self.cfg.oracle_client_dir.trim().is_empty() {
            let dir = self.cfg.oracle_client_dir.trim();
            let path = std::env::var("PATH").unwrap_or_default();
            if !path.contains(dir) {
                let sep = if cfg!(windows) { ";" } else { ":" };
                std::env::set_var("PATH", format!("{dir}{sep}{path}"));
            }
        }
        if let Some(parent) = PathBuf::from(&self.cfg.tnsnames_path).parent() {
            if !self.cfg.tnsnames_path.is_empty() {
                std::env::set_var("TNS_ADMIN", parent);
            }
        }
    }

    fn reload_tns(&mut self) {
        if self.cfg.tnsnames_path.trim().is_empty() {
            self.tns_err = Some("Ruta de tnsnames.ora no configurada".into());
            return;
        }
        match tns::load(&PathBuf::from(&self.cfg.tnsnames_path)) {
            Ok(v) => {
                self.tns = v;
                self.tns_err = None;
            }
            Err(e) => self.tns_err = Some(e),
        }
    }

    fn refresh_files(&mut self) {
        self.files.clear();
        let root = PathBuf::from(&self.cfg.sql_folder);
        if self.cfg.sql_folder.is_empty() || !root.is_dir() {
            return;
        }
        for e in walkdir::WalkDir::new(&root).max_depth(10).into_iter().flatten() {
            let p = e.path();
            if p.is_file()
                && p.extension().map_or(false, |x| {
                    let x = x.to_string_lossy().to_ascii_lowercase();
                    x == "sql" || x == "pks" || x == "pkb" || x == "prc" || x == "fnc" || x == "trg"
                })
            {
                let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                self.files.push((rel, p.to_path_buf()));
            }
        }
        self.files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    }

    fn restore_session(&mut self) {
        let s = config::load_session();
        for st in s.tabs {
            let id = self.new_id();
            let env = st.env.filter(|e| self.cfg.envs.iter().any(|x| x.id == *e));
            let mut tab = EditorTab::new(id, st.title.clone(), String::new(), env);
            if let Some(p) = &st.path {
                let pb = PathBuf::from(p);
                tab.path = Some(pb.clone());
                tab.title = pb.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(st.title);
                match (&st.content, editor::read_text(&pb)) {
                    (Some(c), Ok((_, enc, crlf))) => {
                        tab.text = c.clone();
                        tab.enc = enc;
                        tab.crlf = crlf;
                        tab.dirty = true;
                    }
                    (None, Ok((t, enc, crlf))) => {
                        tab.text = t;
                        tab.enc = enc;
                        tab.crlf = crlf;
                    }
                    (Some(c), Err(_)) => {
                        tab.text = c.clone();
                        tab.dirty = true;
                    }
                    (None, Err(_)) => continue,
                }
            } else {
                tab.text = st.content.unwrap_or_default();
                tab.dirty = !tab.text.is_empty();
            }
            tab.focus_editor = false;
            self.tabs.push(tab);
        }
        if self.tabs.is_empty() {
            let env = self.cfg.envs.first().map(|e| e.id);
            let id = self.new_id();
            self.tabs.push(EditorTab::new(id, "Script-1".into(), String::new(), env));
        }
        self.active = s.active.min(self.tabs.len() - 1);
    }

    fn save_session(&mut self) {
        let s = Session {
            active: self.active,
            tabs: self
                .tabs
                .iter()
                .map(|t| SessionTab {
                    title: t.title.clone(),
                    path: t.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    content: if t.path.is_none() || t.dirty { Some(t.text.clone()) } else { None },
                    env: t.env,
                })
                .collect(),
        };
        config::save_session(&s);
        self.session_dirty = false;
        self.last_session_save = Instant::now();
    }

    fn connect_string(&self, alias: &str) -> String {
        self.tns
            .iter()
            .find(|t| t.alias.eq_ignore_ascii_case(alias))
            .map(|t| t.descriptor.clone())
            .unwrap_or_else(|| alias.to_string())
    }

    /// Garantiza que hay una conexión (o se está abriendo). Devuelve false si
    /// hay que pedir la contraseña antes; `then` se ejecutará después.
    fn ensure_conn(&mut self, env: u64, then: Option<Action>) -> bool {
        if let Some(cs) = self.conns.get(&env) {
            if !matches!(cs.status, ConnStatus::Failed(_)) {
                return true;
            }
        }
        let Some(p) = self.env(env).cloned() else { return false };
        let pass = if !p.password.is_empty() {
            p.password.clone()
        } else if let Some(pw) = self.session_pw.get(&env) {
            pw.clone()
        } else {
            self.pw_prompt = Some(PwPrompt { env, pw: String::new(), then });
            return false;
        };
        let cs = self.connect_string(&p.tns_alias);
        let handle = db::spawn(env, p.user.clone(), pass, cs, p.autocommit, self.tx.clone(), self.ctx.clone());
        self.nav.remove(&env);
        self.conns.insert(
            env,
            ConnState { handle, status: ConnStatus::Connecting, autocommit: p.autocommit, pending: false },
        );
        true
    }

    fn send(&self, env: u64, r: Req) {
        if let Some(cs) = self.conns.get(&env) {
            cs.handle.send(r);
        }
    }

    // --------------------------------------------------------- respuestas BD

    fn poll_db(&mut self) {
        while let Ok((env, r)) = self.rx.try_recv() {
            let mut pk_reqs: Vec<Req> = Vec::new();
            match r {
                Resp::Connected => {
                    if let Some(cs) = self.conns.get_mut(&env) {
                        cs.status = ConnStatus::Connected;
                    }
                }
                Resp::ConnectFailed(e) => {
                    let name = self.env(env).map(|p| p.name.clone()).unwrap_or_default();
                    if let Some(cs) = self.conns.get_mut(&env) {
                        cs.status = ConnStatus::Failed(e.clone());
                    }
                    self.session_pw.remove(&env);
                    for t in self.tabs.iter_mut().filter(|t| t.env == Some(env) && t.running) {
                        t.running = false;
                        t.log(LogKind::Err, format!("No se pudo conectar a {name}: {e}"));
                        t.result_sel = None;
                    }
                    self.toast(format!("Error de conexión ({name}): {e}"), true);
                }
                Resp::Result { tab, replace, outcome } => {
                    let Some(t) = self.tab_mut(tab) else { continue };
                    match outcome {
                        Outcome::Rows(d) => {
                            t.log(
                                LogKind::Ok,
                                format!(
                                    "{} fila(s){} en {} ms  ·  {}",
                                    d.rows.len(),
                                    if d.truncated { " (límite alcanzado)" } else { "" },
                                    d.elapsed_ms,
                                    preview(&d.sql)
                                ),
                            );
                            let rv = ResultView::new(d);
                            if !rv.sql_table.is_empty() {
                                pk_reqs.push(Req::PrimaryKey { tab, uid: rv.uid, table: rv.sql_table.clone() });
                            }
                            match replace {
                                Some(i) if i < t.results.len() => {
                                    t.results[i] = rv;
                                    t.result_sel = Some(i);
                                }
                                _ => {
                                    t.results.push(rv);
                                    t.result_sel = Some(t.results.len() - 1);
                                }
                            }
                        }
                        Outcome::Affected { sql, kind, rows, ms } => {
                            let msg = if kind == "DML" {
                                format!("{rows} fila(s) afectada(s) en {ms} ms  ·  {}", preview(&sql))
                            } else {
                                format!("{kind} correcto en {ms} ms  ·  {}", preview(&sql))
                            };
                            t.log(LogKind::Ok, msg);
                            if t.results.is_empty() {
                                t.result_sel = None;
                            }
                        }
                        Outcome::Error { sql, msg } => {
                            t.log(LogKind::Err, format!("{msg}\n    en: {}", preview(&sql)));
                            t.last_error = Some(format!("{msg}\nSentencia:\n{sql}"));
                            t.result_sel = None;
                        }
                        Outcome::Output(lines) => {
                            for l in lines {
                                t.log(LogKind::Output, l);
                            }
                        }
                    }
                }
                Resp::Done { tab, ms } => {
                    if let Some(t) = self.tab_mut(tab) {
                        t.running = false;
                        t.log(LogKind::Info, format!("— terminado en {ms} ms —"));
                    }
                }
                Resp::Applied { tab, ridx, res } => {
                    let max_rows = self.cfg.max_rows.unwrap_or(usize::MAX);
                    let mut requery = None;
                    let mut err = None;
                    if let Some(t) = self.tab_mut(tab) {
                        match res {
                            Ok(n) => {
                                t.log(LogKind::Ok, format!("{n} cambio(s) guardado(s)"));
                                if let Some(rv) = t.results.get(ridx) {
                                    requery = Some(rv.data.sql.clone());
                                    t.running = true;
                                    t.run_started = Instant::now();
                                }
                            }
                            Err(e) => {
                                t.log(LogKind::Err, format!("Error al guardar: {e}"));
                                err = Some(e);
                            }
                        }
                    }
                    if let Some(e) = err {
                        self.toast(format!("No se guardaron los cambios: {e}"), true);
                    }
                    if let Some(sql) = requery {
                        self.send(
                            env,
                            Req::Execute { tab, stmts: vec![sql], max_rows, dbms_output: false, replace: Some(ridx) },
                        );
                    }
                }
                Resp::Tx { pending } => {
                    if let Some(cs) = self.conns.get_mut(&env) {
                        cs.pending = pending;
                    }
                }
                Resp::Schemas(v) => self.nav.entry(env).or_default().schemas = Some(v),
                Resp::Objects { owner, items } => {
                    self.nav.entry(env).or_default().objects.insert(owner, items);
                }
                Resp::Columns { owner, table, cols } => {
                    let me = self.env(env).map(|e| e.user.to_uppercase()).unwrap_or_default();
                    let nav = self.nav.entry(env).or_default();
                    nav.ac_cols.insert(format!("{owner}.{table}"), cols.clone());
                    if owner == me {
                        nav.ac_cols.entry(table.clone()).or_insert_with(|| cols.clone());
                    }
                    nav.columns.insert((owner, table), cols);
                }
                Resp::AiContext(text) => {
                    if let Some((prof, mut content)) = self.ai.pending.take() {
                        if !text.trim().is_empty() {
                            content.push_str(&format!("{AI_SCHEMA}\n{text}"));
                        }
                        self.ai_dispatch(prof, content);
                    }
                }
                Resp::Describe(r) => match r {
                    Ok(info) => {
                        let id = self.new_id();
                        // si ya está abierta, sustituirla
                        self.table_wins.retain(|w| !(w.env == env && w.info.owner == info.owner && w.info.name == info.name));
                        self.table_wins.push(viewers::TableWin { id, env, info, open: true });
                    }
                    Err(e) => self.toast(e, true),
                },
                Resp::Lob { tab, uid, row, col, data } => {
                    for w in self.lob_wins.iter_mut().filter(|w| w.key == (tab, uid, row, col)) {
                        w.content = match &data {
                            Ok(b) => match viewers::bytes_as_text(b) {
                                Some(t) => viewers::LobContent::Text(t),
                                _ => viewers::LobContent::Bytes(b.clone()),
                            },
                            Err(e) => viewers::LobContent::Error(e.clone()),
                        };
                    }
                }
                Resp::PrimaryKey { tab, uid, cols } => {
                    if let Some(rv) = self.tab_mut(tab).and_then(|t| t.results.iter_mut().find(|r| r.uid == uid)) {
                        rv.set_pk(cols);
                    }
                }
                Resp::AcColumns { key, cols } => {
                    self.nav.entry(env).or_default().ac_cols.insert(key, cols);
                }
                Resp::Ddl { name, text } => {
                    self.actions.push(Action::NewTab {
                        env: Some(env),
                        text,
                        title: Some(format!("DDL {name}")),
                        run: false,
                    });
                }
                Resp::Exported { path, res } => match res {
                    Ok(n) => self.toast(format!("Exportadas {n} filas a {}", path.display()), false),
                    Err(e) => self.toast(format!("Error exportando: {e}"), true),
                },
                Resp::MetaError(e) => self.toast(e, true),
            }
            for r in pk_reqs {
                self.send(env, r);
            }
        }
        // respuestas de IA
        if let Some(rx) = &self.ai.rx {
            if let Ok(r) = rx.try_recv() {
                self.ai.busy = false;
                self.ai.rx = None;
                match r {
                    Ok(t) => self.ai.msgs.push(("assistant".into(), t)),
                    Err(e) => {
                        self.ai.msgs.pop(); // quitar la pregunta para poder reintentar
                        self.toast(format!("IA: {e}"), true);
                    }
                }
            }
        }
    }

    // --------------------------------------------------------------- acciones

    fn process_actions(&mut self) {
        let acts = std::mem::take(&mut self.actions);
        for a in acts {
            self.do_action(a);
        }
    }

    fn do_action(&mut self, a: Action) {
        match a {
            Action::Run(tab_id, mode) => {
                let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) else { return };
                let stmts: Vec<String> = match (mode, t.selection()) {
                    (_, Some(sel)) => sqlsplit::split(&sel, false).into_iter().map(|s| s.text).collect(),
                    (RunMode::Script, None) => sqlsplit::split(&t.text, false).into_iter().map(|s| s.text).collect(),
                    (_, None) => sqlsplit::at_cursor(&t.text, t.cursor_byte()).into_iter().map(|s| s.text).collect(),
                };
                let target = match mode {
                    RunMode::Statement => Target::Current,
                    RunMode::NewTab => Target::Append,
                    RunMode::Script => Target::Clear,
                };
                self.do_action(Action::RunStmts(tab_id, stmts, target));
            }
            Action::RunStmts(tab_id, stmts, target) => {
                let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) else { return };
                if t.running || stmts.is_empty() {
                    return;
                }
                let Some(env) = t.env else {
                    self.toast("Selecciona un entorno para esta pestaña", true);
                    return;
                };
                // Varias sentencias en "actual" = script: cada SELECT en su pestaña
                let target = if target == Target::Current && stmts.len() > 1 { Target::Clear } else { target };
                let replace = match target {
                    Target::Current => t.result_sel.filter(|i| *i < t.results.len()),
                    _ => None,
                };
                if let Some(i) = replace {
                    if t.results[i].pending() > 0 {
                        self.toast("El resultado actual tiene cambios sin validar: valídalos, descártalos o ejecuta en una pestaña nueva (Ctrl+Shift+Enter)", true);
                        return;
                    }
                }
                let dbms = t.dbms_output;
                if !self.ensure_conn(env, Some(Action::RunStmts(tab_id, stmts.clone(), target))) {
                    return;
                }
                let max_rows = self.cfg.max_rows.unwrap_or(usize::MAX);
                self.cfg.show_results = true;
                if let Some(t) = self.tab_mut(tab_id) {
                    t.running = true;
                    t.run_started = Instant::now();
                    t.last_error = None;
                    if target == Target::Clear {
                        t.results.clear();
                        t.result_sel = None;
                    }
                    if stmts.len() > 1 {
                        t.log(LogKind::Info, format!("Ejecutando script ({} sentencias)…", stmts.len()));
                    }
                }
                self.send(env, Req::Execute { tab: tab_id, stmts, max_rows, dbms_output: dbms, replace });
            }
            Action::AcNeed(env, needs) => {
                for n in needs {
                    match n {
                        crate::complete::Need::Cols(k) => self.load_meta(env, format!("A:{k}"), Req::AcColumns(k)),
                        crate::complete::Need::Objects(o) => self.load_meta(env, format!("O:{o}"), Req::Objects(o)),
                    }
                }
                self.load_meta(env, "S".into(), Req::Schemas);
            }
            Action::Cancel(tab_id) => {
                if let Some(env) = self.tabs.iter().find(|t| t.id == tab_id).and_then(|t| t.env) {
                    if let Some(cs) = self.conns.get(&env) {
                        cs.handle.cancel();
                    }
                }
            }
            Action::Commit(env) => self.send(env, Req::Commit),
            Action::Rollback(env) => self.send(env, Req::Rollback),
            Action::SetAutocommit(env, v) => {
                if let Some(p) = self.cfg.envs.iter_mut().find(|e| e.id == env) {
                    p.autocommit = v;
                }
                config::save(&self.cfg);
                if let Some(cs) = self.conns.get_mut(&env) {
                    cs.autocommit = v;
                    cs.handle.send(Req::SetAutocommit(v));
                }
            }
            Action::SetTabEnv(tab_id, env) => {
                if let Some(t) = self.tab_mut(tab_id) {
                    t.env = env;
                }
                self.session_dirty = true;
                if let Some(e) = env {
                    self.ensure_conn(e, None);
                }
            }
            Action::Grid(tab_id, ridx, ga) => self.grid_action(tab_id, ridx, ga),
            Action::Reload(tab_id) => {
                let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) else { return };
                let Some(ri) = t.result_sel.filter(|i| *i < t.results.len()) else {
                    self.toast("No hay ningún resultado que recargar", false);
                    return;
                };
                if t.running {
                    return;
                }
                if t.results[ri].pending() > 0 {
                    self.toast("El resultado tiene cambios sin validar: valídalos o descártalos antes de recargar", true);
                    return;
                }
                let sql = t.results[ri].data.sql.clone();
                self.do_action(Action::RunStmts(tab_id, vec![sql], Target::Current));
            }
            Action::OpenPath(p) => self.open_path(p),
            Action::OpenDialog => {
                let mut d = rfd::FileDialog::new().add_filter("SQL", &["sql", "pks", "pkb", "prc", "fnc", "trg", "txt"]);
                if !self.cfg.sql_folder.is_empty() {
                    d = d.set_directory(&self.cfg.sql_folder);
                }
                if let Some(files) = d.pick_files() {
                    for f in files {
                        self.open_path(f);
                    }
                }
            }
            Action::NewTab { env, text, title, run } => {
                let id = self.new_id();
                let n = self.tabs.len() + 1;
                let env = env.or_else(|| self.tabs.get(self.active).and_then(|t| t.env));
                let tab = EditorTab::new(id, title.unwrap_or_else(|| format!("Script-{n}")), text, env);
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
                self.session_dirty = true;
                if run {
                    if let Some(t) = self.tabs.last_mut() {
                        let len = t.text.chars().count();
                        t.cursor = (0, len);
                    }
                    self.do_action(Action::Run(id, RunMode::Statement));
                    if let Some(t) = self.tabs.last_mut() {
                        t.cursor = (0, 0);
                    }
                }
            }
            Action::CloseTab(id) => {
                if self.tabs.iter().any(|t| t.id == id && t.dirty && !(t.path.is_none() && t.text.trim().is_empty())) {
                    self.confirm_close_tab = Some(id);
                } else {
                    self.do_action(Action::ForceCloseTab(id));
                }
            }
            Action::ForceCloseTab(id) => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.tabs.remove(i);
                    if self.active >= i && self.active > 0 {
                        self.active -= 1;
                    }
                }
                if self.tabs.is_empty() {
                    self.do_action(Action::NewTab { env: None, text: String::new(), title: None, run: false });
                }
                self.session_dirty = true;
            }
            Action::Save(id) => {
                let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else { return };
                match t.path.clone() {
                    Some(p) => match editor::write_text(&p, &t.text, t.enc, t.crlf) {
                        Ok(enc) => {
                            t.enc = enc;
                            t.dirty = false;
                            self.session_dirty = true;
                        }
                        Err(e) => {
                            let msg = format!("No se pudo guardar {}: {e}", p.display());
                            self.toast(msg, true);
                        }
                    },
                    None => self.do_action(Action::SaveAs(id)),
                }
            }
            Action::SaveAs(id) => {
                let mut d = rfd::FileDialog::new().add_filter("SQL", &["sql"]);
                if !self.cfg.sql_folder.is_empty() {
                    d = d.set_directory(&self.cfg.sql_folder);
                }
                if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                    d = d.set_file_name(format!("{}.sql", t.title.trim_end_matches(".sql")));
                }
                if let Some(p) = d.save_file() {
                    if let Some(t) = self.tab_mut(id) {
                        t.path = Some(p.clone());
                        t.title = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    }
                    self.do_action(Action::Save(id));
                    self.refresh_files();
                }
            }
            Action::Connect(env) => {
                self.ensure_conn(env, None);
            }
            Action::Disconnect(env) => {
                if let Some(cs) = self.conns.remove(&env) {
                    cs.handle.send(Req::Disconnect);
                }
                self.nav.remove(&env);
            }
            Action::LoadSchemas(env) => self.load_meta(env, "S".into(), Req::Schemas),
            Action::LoadObjects(env, owner) => self.load_meta(env, format!("O:{owner}"), Req::Objects(owner)),
            Action::LoadColumns(env, owner, table) => {
                self.load_meta(env, format!("C:{owner}.{table}"), Req::Columns(owner, table))
            }
            Action::Ddl(env, owner, name, otype) => self.send(env, Req::Ddl { owner, name, otype }),
            Action::Describe(env, name) => {
                if !self.ensure_conn(env, Some(Action::Describe(env, name.clone()))) {
                    return;
                }
                self.send(env, Req::Describe(name));
            }
            Action::InsertText(s) => {
                let ctx = self.ctx.clone();
                if let Some(t) = self.tabs.get_mut(self.active) {
                    editor::insert_at_cursor(&ctx, t, &s);
                }
            }
            Action::Ai(kind) => self.ai_send(kind),
            Action::RefreshFiles => self.refresh_files(),
            Action::ReloadTns => self.reload_tns(),
        }
    }

    fn load_meta(&mut self, env: u64, key: String, req: Req) {
        if !matches!(self.conns.get(&env).map(|c| &c.status), Some(ConnStatus::Connected | ConnStatus::Connecting)) {
            return;
        }
        let nav = self.nav.entry(env).or_default();
        if nav.requested.insert(key) {
            self.send(env, req);
        }
    }

    fn open_path(&mut self, p: PathBuf) {
        if let Some(i) = self.tabs.iter().position(|t| t.path.as_ref() == Some(&p)) {
            self.active = i;
            return;
        }
        match editor::read_text(&p) {
            Ok((text, enc, crlf)) => {
                let id = self.new_id();
                let env = self.tabs.get(self.active).and_then(|t| t.env).or(self.cfg.envs.first().map(|e| e.id));
                let title = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                let mut tab = EditorTab::new(id, title, text, env);
                tab.path = Some(p);
                tab.enc = enc;
                tab.crlf = crlf;
                // Reutilizar una pestaña vacía sin fichero
                if let Some(t) = self.tabs.get(self.active) {
                    if t.path.is_none() && t.text.trim().is_empty() && t.results.is_empty() {
                        self.tabs.remove(self.active);
                    }
                }
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
                self.session_dirty = true;
            }
            Err(e) => self.toast(format!("No se pudo abrir {}: {e}", p.display()), true),
        }
    }

    fn grid_action(&mut self, tab_id: u64, ridx: usize, ga: GridAction) {
        let max_rows = self.cfg.max_rows.unwrap_or(usize::MAX);
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
        let env = t.env;
        let Some(rv) = t.results.get_mut(ridx) else { return };
        match ga {
            GridAction::ViewValue { key, col } => {
                let n = rv.data.rows.len();
                let Some(cm) = rv.data.columns.get(col) else { return };
                let title = format!("{} · fila {} ({})", cm.name, key + 1, cm.type_name);
                let wkey = (tab_id, rv.uid, key, col);
                let content = if cm.binary && key < n {
                    let req = Req::Lob {
                        tab: tab_id,
                        uid: rv.uid,
                        row: key,
                        col,
                        sql: rv.data.sql.clone(),
                        rowid: rv.data.rowids.as_ref().and_then(|r| r.get(key).cloned()),
                        table: rv.data.table.clone(),
                        col_name: cm.name.clone(),
                    };
                    match env {
                        Some(env) if self.conns.contains_key(&env) => {
                            self.send(env, req);
                            viewers::LobContent::Loading
                        }
                        _ => viewers::LobContent::Error("La pestaña no está conectada".into()),
                    }
                } else {
                    let v = if key < n || key - n < rv.inserted.len() { rv.cell_value(key, col) } else { None };
                    viewers::LobContent::Text(v.unwrap_or_default())
                };
                self.lob_wins.retain(|w| w.key != wkey);
                let id = self.new_id();
                self.lob_wins.push(viewers::LobWin { id, title, key: wkey, content, wrap: true, open: true });
            }
            GridAction::OpenSql(sql) => {
                let title = format!("{}.sql", rv.sql_table.replace(['.', '"'], "_").to_lowercase());
                self.do_action(Action::NewTab { env, text: sql, title: Some(title), run: false });
            }
            GridAction::Discard => rv.discard(),
            GridAction::Commit => {
                if let Some(env) = env {
                    self.send(env, Req::Commit);
                }
            }
            GridAction::Rollback => {
                if let Some(env) = env {
                    self.send(env, Req::Rollback);
                }
            }
            GridAction::Apply => {
                let ops = rv.build_ops();
                let table = rv.data.table.clone().unwrap_or_default();
                if let Some(env) = env {
                    self.send(env, Req::Apply { tab: tab_id, ridx, table, ops });
                }
            }
            GridAction::ExportLoaded => {
                let rows = rv.visible_rows();
                let cols = rv.data.columns.clone();
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("Excel", &["xlsx"])
                    .set_file_name("resultado.xlsx")
                    .save_file()
                {
                    match export::write_rows(&p, &cols, &rows) {
                        Ok(n) => self.toast(format!("Exportadas {n} filas a {}", p.display()), false),
                        Err(e) => self.toast(format!("Error exportando: {e}"), true),
                    }
                }
            }
            GridAction::ExportFull => {
                let sql = rv.data.sql.clone();
                if let (Some(env), Some(p)) = (
                    env,
                    rfd::FileDialog::new().add_filter("Excel", &["xlsx"]).set_file_name("resultado.xlsx").save_file(),
                ) {
                    self.toast("Exportando en segundo plano…", false);
                    self.send(env, Req::Export { sql, path: p });
                }
            }
            GridAction::Requery { all } => {
                let sql = rv.data.sql.clone();
                if rv.pending() > 0 {
                    self.toast("Hay cambios sin guardar en el resultado: guárdalos o descártalos antes", true);
                    return;
                }
                if let Some(env) = env {
                    t.running = true;
                    t.run_started = Instant::now();
                    let max_rows = if all { usize::MAX } else { max_rows };
                    self.send(env, Req::Execute { tab: tab_id, stmts: vec![sql], max_rows, dbms_output: false, replace: Some(ridx) });
                }
            }
        }
    }

    fn ai_send(&mut self, kind: AiKind) {
        if self.ai.busy {
            return;
        }
        let Some(prof) = self.cfg.ai.get(self.cfg.ai_active).cloned() else {
            self.toast("Configura un proveedor de IA en Ajustes", true);
            return;
        };
        if prof.api_key.is_empty() && !matches!(prof.provider, AiProvider::Ollama | AiProvider::OpenAICompatible) {
            self.toast(format!("Falta la API key de «{}» (Ajustes ➡ IA)", prof.name), true);
            self.show_settings = true;
            return;
        }
        let (script, stmt, last_err, env) = match self.tabs.get(self.active) {
            Some(t) => {
                let stmt = t.selection().or_else(|| sqlsplit::at_cursor(&t.text, t.cursor_byte()).map(|s| s.text)).unwrap_or_default();
                (t.text.clone(), stmt, t.last_error.clone(), t.env)
            }
            None => (String::new(), String::new(), None, None),
        };
        let question = match kind {
            AiKind::Free => {
                let q = self.ai.input.trim().to_string();
                if q.is_empty() {
                    return;
                }
                self.ai.input.clear();
                q
            }
            AiKind::Explain => "Explica qué hace la sentencia actual y señala posibles problemas.".into(),
            AiKind::Optimize => "Propón una versión optimizada para Oracle de la sentencia actual (índices, reescritura, hints si procede) y explica por qué.".into(),
            AiKind::FixError => match &last_err {
                Some(e) => format!("Al ejecutar obtuve este error. Explícalo y corrige el SQL:\n{e}"),
                None => {
                    self.toast("No hay ningún error reciente en esta pestaña", false);
                    return;
                }
            },
        };
        let mut content = question.clone();
        let with_sql = self.ai.include_sql || kind != AiKind::Free;
        let mut tables: Vec<String> = Vec::new();
        if with_sql && !script.trim().is_empty() {
            content.push_str(AI_SQL);
            if !stmt.trim().is_empty() {
                let st: String = stmt.chars().take(20_000).collect();
                content.push_str(&format!("\nSentencia que estoy escribiendo (bajo el cursor o seleccionada):\n```sql\n{st}\n```\n"));
            }
            if script.trim() != stmt.trim() {
                let sc: String = script.chars().take(30_000).collect();
                content.push_str(&format!("\nScript completo del editor:\n```sql\n{sc}\n```\n"));
            }
            // tablas de la sentencia actual primero, luego las del resto del script
            for src in [&stmt, &script] {
                for st in sqlsplit::split(src, false) {
                    for (t, _) in crate::complete::table_refs(&st.text) {
                        let k = crate::complete::norm_key(&t);
                        if !tables.contains(&k) {
                            tables.push(k);
                        }
                    }
                }
            }
        }
        // tablas del esquema nombradas en la pregunta
        if let Some(nav) = env.and_then(|e| self.nav.get(&e)) {
            let user = env.and_then(|e| self.env(e)).map(|e| e.user.to_uppercase()).unwrap_or_default();
            if let Some(objs) = nav.objects.get(&user) {
                for w in question.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '#')) {
                    let w = w.to_uppercase();
                    if w.len() >= 3 && objs.iter().any(|(n, _)| *n == w) && !tables.contains(&w) {
                        tables.push(w);
                    }
                }
            }
        }
        let connected = env.map_or(false, |e| matches!(self.conns.get(&e).map(|c| &c.status), Some(ConnStatus::Connected)));
        if let (true, false, Some(env)) = (connected, tables.is_empty(), env) {
            // pedir columnas, claves y relaciones a la base de datos y enviar después
            self.ai.pending = Some((prof, content));
            self.ai.busy = true;
            self.send(env, Req::AiContext(tables));
        } else {
            self.ai_dispatch(prof, content);
        }
    }

    fn ai_dispatch(&mut self, prof: crate::config::AiProfile, content: String) {
        self.ai.msgs.push(("user".into(), content));
        let msgs = self.ai.msgs.clone();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = ai::chat(&prof, &msgs);
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.ai.rx = Some(rx);
        self.ai.busy = true;
    }

    // ------------------------------------------------------------- atajos

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let cmd = Modifiers::COMMAND;
        let cs = Modifiers::COMMAND | Modifiers::SHIFT;
        let sc = |m, k| KeyboardShortcut::new(m, k);
        let tab_id = self.tabs.get(self.active).map(|t| t.id);
        let mut acts = Vec::new();
        let mut toggle_left = false;
        let mut toggle_ai = false;
        let mut toggle_wrap = false;
        let mut toggle_results = false;
        let mut find: Option<bool> = None;
        let mut f3: Option<bool> = None;
        let mut tab_step: i32 = 0;
        let mut env_n: Option<usize> = None;
        ctx.input_mut(|i| {
            if i.consume_shortcut(&sc(cs, Key::A)) {
                toggle_ai = true;
            }
            if i.consume_shortcut(&sc(cs, Key::S)) {
                if let Some(id) = tab_id {
                    acts.push(Action::SaveAs(id));
                }
            }
            if i.consume_shortcut(&sc(cs, Key::Tab)) {
                tab_step = -1;
            }
            if i.consume_shortcut(&sc(cmd, Key::Tab)) {
                tab_step = 1;
            }
            if i.consume_shortcut(&sc(cs, Key::Enter)) {
                if let Some(id) = tab_id {
                    acts.push(Action::Run(id, RunMode::NewTab));
                }
            }
            if i.consume_shortcut(&sc(cmd, Key::Enter)) {
                if let Some(id) = tab_id {
                    acts.push(Action::Run(id, RunMode::Statement));
                }
            }
            if i.consume_shortcut(&sc(Modifiers::ALT, Key::X)) {
                if let Some(id) = tab_id {
                    acts.push(Action::Run(id, RunMode::Script));
                }
            }
            if i.consume_shortcut(&sc(cmd, Key::S)) {
                if let Some(id) = tab_id {
                    acts.push(Action::Save(id));
                }
            }
            if i.consume_shortcut(&sc(cmd, Key::N)) {
                acts.push(Action::NewTab { env: None, text: String::new(), title: None, run: false });
            }
            if i.consume_shortcut(&sc(cmd, Key::O)) {
                acts.push(Action::OpenDialog);
            }
            if i.consume_shortcut(&sc(cmd, Key::W)) {
                if let Some(id) = tab_id {
                    acts.push(Action::CloseTab(id));
                }
            }
            if i.consume_shortcut(&sc(cmd, Key::J)) {
                toggle_results = true;
            }
            if i.consume_shortcut(&sc(cmd, Key::B)) {
                toggle_left = true;
            }
            if i.consume_shortcut(&sc(cmd, Key::H)) {
                find = Some(true);
            }
            if i.consume_shortcut(&sc(cmd, Key::F)) {
                find = Some(false);
            }
            if i.consume_shortcut(&sc(Modifiers::ALT, Key::Z)) {
                toggle_wrap = true;
            }
            if i.consume_shortcut(&sc(Modifiers::NONE, Key::F5)) {
                if let Some(id) = tab_id {
                    acts.push(Action::Reload(id));
                }
            }
            if i.consume_shortcut(&sc(Modifiers::SHIFT, Key::F3)) {
                f3 = Some(false);
            }
            if i.consume_shortcut(&sc(Modifiers::NONE, Key::F3)) {
                f3 = Some(true);
            }
            let nums = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
            for (n, k) in nums.iter().enumerate() {
                if i.consume_shortcut(&sc(Modifiers::ALT, *k)) {
                    env_n = Some(n);
                }
            }
        });
        if toggle_results {
            self.cfg.show_results = !self.cfg.show_results;
        }
        if toggle_left {
            self.cfg.show_left = !self.cfg.show_left;
        }
        if toggle_ai {
            self.cfg.show_ai = !self.cfg.show_ai;
        }
        if toggle_wrap {
            self.cfg.word_wrap = !self.cfg.word_wrap;
            config::save(&self.cfg);
        }
        if tab_step != 0 && !self.tabs.is_empty() {
            let n = self.tabs.len() as i32;
            self.active = ((self.active as i32 + tab_step).rem_euclid(n)) as usize;
        }
        if let (Some(n), Some(id)) = (env_n, tab_id) {
            if let Some(e) = self.cfg.envs.get(n) {
                acts.push(Action::SetTabEnv(id, Some(e.id)));
            }
        }
        if let Some(t) = self.tabs.get_mut(self.active) {
            if let Some(rep) = find {
                t.find.open = true;
                t.find.replace = rep;
                t.find.focus = true;
                if let Some(sel) = t.selection() {
                    if !sel.contains('\n') {
                        t.find.query = sel;
                    }
                }
            }
            if let Some(fwd) = f3 {
                editor::find_next(ctx, t, fwd);
            }
        }
        self.actions.extend(acts);
    }

    // ---------------------------------------------------------------- tema

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let key = (self.cfg.dark, self.cfg.font_size.to_bits());
        if self.applied_theme == Some(key) {
            return;
        }
        self.applied_theme = Some(key);
        let dark = self.cfg.dark;
        let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        let accent = Color32::from_rgb(0x3b, 0x82, 0xf6);
        v.window_rounding = 6.0.into();
        v.menu_rounding = 4.0.into();
        v.hyperlink_color = accent;
        v.selection.bg_fill = if dark { Color32::from_rgb(0x26, 0x4f, 0x78) } else { Color32::from_rgb(0xb3, 0xd4, 0xfc) };
        if dark {
            v.panel_fill = Color32::from_rgb(0x1f, 0x20, 0x23);
            v.window_fill = Color32::from_rgb(0x26, 0x27, 0x2b);
            v.extreme_bg_color = Color32::from_rgb(0x18, 0x19, 0x1b);
            v.faint_bg_color = Color32::from_rgb(0x26, 0x27, 0x2b);
        } else {
            v.panel_fill = Color32::from_rgb(0xf6, 0xf7, 0xf9);
            v.window_fill = Color32::WHITE;
            v.extreme_bg_color = Color32::WHITE;
            v.faint_bg_color = Color32::from_rgb(0xee, 0xf0, 0xf3);
        }
        ctx.set_visuals(v);
        let fs = self.cfg.font_size;
        ctx.style_mut(|s| {
            s.spacing.item_spacing = egui::vec2(6.0, 4.0);
            s.spacing.button_padding = egui::vec2(6.0, 2.0);
            s.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(fs));
            s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(13.5));
            s.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(13.5));
        });
    }

    // ------------------------------------------------------------------- UI

    fn ui_menu(&mut self, ctx: &egui::Context) {
        let tab_id = self.tabs.get(self.active).map(|t| t.id);
        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("Archivo", |ui| {
                    if ui.button("Nuevo script        Ctrl+N").clicked() {
                        self.actions.push(Action::NewTab { env: None, text: String::new(), title: None, run: false });
                        ui.close_menu();
                    }
                    if ui.button("Abrir…                  Ctrl+O").clicked() {
                        self.actions.push(Action::OpenDialog);
                        ui.close_menu();
                    }
                    if let Some(id) = tab_id {
                        if ui.button("Guardar                Ctrl+S").clicked() {
                            self.actions.push(Action::Save(id));
                            ui.close_menu();
                        }
                        if ui.button("Guardar como…   Ctrl+Shift+S").clicked() {
                            self.actions.push(Action::SaveAs(id));
                            ui.close_menu();
                        }
                        if ui.button("Cerrar pestaña     Ctrl+W").clicked() {
                            self.actions.push(Action::CloseTab(id));
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button("Entornos", |ui| {
                    if ui.button("Gestionar entornos…").clicked() {
                        self.show_envs = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    for e in &self.cfg.envs {
                        let connected = self.conns.contains_key(&e.id);
                        let label = format!("{} {}", if connected { "⏏ Desconectar" } else { "🔌 Conectar" }, e.name);
                        if ui.button(RichText::new(label).color(color(e.color))).clicked() {
                            self.actions.push(if connected { Action::Disconnect(e.id) } else { Action::Connect(e.id) });
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button("Ver", |ui| {
                    ui.checkbox(&mut self.cfg.show_left, "Panel lateral (Ctrl+B)");
                    ui.checkbox(&mut self.cfg.show_results, "Panel de resultados (Ctrl+J)");
                    ui.checkbox(&mut self.cfg.show_ai, "Panel de IA (Ctrl+Shift+A)");
                    if ui.checkbox(&mut self.cfg.word_wrap, "Ajuste de línea (Alt+Z)").changed() {
                        config::save(&self.cfg);
                    }
                    if ui.checkbox(&mut self.cfg.grid_striped, "Filas alternas en resultados").changed() {
                        config::save(&self.cfg);
                    }
                    ui.separator();
                    if ui.radio(self.cfg.dark, "Tema oscuro").clicked() {
                        self.cfg.dark = true;
                        config::save(&self.cfg);
                    }
                    if ui.radio(!self.cfg.dark, "Tema claro").clicked() {
                        self.cfg.dark = false;
                        config::save(&self.cfg);
                    }
                });
                if ui.button("Ajustes").clicked() {
                    self.show_settings = true;
                }
                ui.menu_button("Ayuda", |ui| {
                    ui.label(RichText::new("Atajos").strong());
                    for (k, d) in [
                        ("Ctrl+Enter", "Ejecutar sentencia bajo el cursor / selección"),
                        ("Ctrl+Shift+Enter", "Ejecutar en una pestaña de resultados nueva"),
                        ("Alt+X", "Ejecutar script completo"),
                        ("F5", "Recargar el resultado actual"),
                        ("Ctrl+Espacio", "Autocompletar"),
                        ("Alt+1…9", "Cambiar el entorno de la pestaña"),
                        ("Ctrl+F / Ctrl+H", "Buscar / reemplazar"),
                        ("F3 / Shift+F3", "Siguiente / anterior coincidencia"),
                        ("Ctrl+N / O / S / W", "Nuevo / abrir / guardar / cerrar"),
                        ("Ctrl+Tab", "Siguiente pestaña"),
                        ("Ctrl+B", "Mostrar/ocultar panel lateral"),
                        ("Ctrl+J", "Mostrar/ocultar panel de resultados"),
                        ("Ctrl+Shift+A", "Mostrar/ocultar IA"),
                        ("Doble clic / F2", "Editar celda del resultado"),
                        ("Ctrl/Mayús+clic", "Seleccionar varias filas del resultado"),
                        ("Alt+Z", "Ajuste de línea"),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(k).monospace());
                            ui.label(d);
                        });
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let icon = if self.cfg.dark { "☀" } else { "🌙" };
                    if ui.button(icon).on_hover_text("Cambiar tema").clicked() {
                        self.cfg.dark = !self.cfg.dark;
                        config::save(&self.cfg);
                    }
                    if ui.selectable_label(self.cfg.show_ai, "✨ IA").clicked() {
                        self.cfg.show_ai = !self.cfg.show_ai;
                    }
                    if ui.selectable_label(self.cfg.show_results, "📊").on_hover_text("Mostrar/ocultar el panel de resultados (Ctrl+J)").clicked() {
                        self.cfg.show_results = !self.cfg.show_results;
                    }
                    if ui.selectable_label(self.cfg.show_left, "☰").on_hover_text("Mostrar/ocultar el panel lateral (Ctrl+B)").clicked() {
                        self.cfg.show_left = !self.cfg.show_left;
                    }
                });
            });
        });
    }

    fn ui_status(&mut self, ctx: &egui::Context) {
        let mut enc_act: Option<EncAct> = None;
        // campo "Límite" (se saca de self para poder usarlo dentro del panel)
        let mut limit_buf = std::mem::take(&mut self.limit_buf);
        let mut max_rows = self.cfg.max_rows;
        let mut save_cfg = false;
        egui::TopBottomPanel::bottom("status").exact_height(22.0).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                if let Some(t) = self.tabs.get(self.active) {
                    if let Some(env) = t.env.and_then(|e| self.env(e)) {
                        ui.label(RichText::new(format!("⚫ {}", env.name)).color(color(env.color)).small());
                        let (st, ac, pend) = match self.conns.get(&env.id) {
                            Some(c) => (
                                match &c.status {
                                    ConnStatus::Connected => "conectado".to_string(),
                                    ConnStatus::Connecting => "conectando…".to_string(),
                                    ConnStatus::Failed(_) => "error".to_string(),
                                },
                                c.autocommit,
                                c.pending,
                            ),
                            None => ("desconectado".to_string(), env.autocommit, false),
                        };
                        ui.label(RichText::new(format!("{}@{} · {st}", env.user, env.tns_alias)).small().weak());
                        ui.label(RichText::new(if ac { "Auto-commit" } else { "Commit manual" }).small());
                        if pend {
                            ui.label(RichText::new("⚠ transacción pendiente").small().color(Color32::from_rgb(0xe0, 0x9b, 0x2d)));
                        }
                    } else {
                        ui.label(RichText::new("sin entorno").small().weak());
                    }
                    ui.separator();
                    ui.label(RichText::new("Límite de filas:").small());
                    let valid = limit_buf.trim().is_empty() || limit_buf.trim().parse::<usize>().map_or(false, |n| n > 0);
                    let r = ui
                        .add(
                            egui::TextEdit::singleline(&mut limit_buf)
                                .desired_width(64.0)
                                .font(egui::TextStyle::Small)
                                .hint_text("todas")
                                .text_color_opt((!valid).then_some(Color32::LIGHT_RED)),
                        )
                        .on_hover_text("Número máximo de filas a recuperar. Vacío = traer todas las filas.");
                    if r.changed() && valid {
                        max_rows = limit_buf.trim().parse::<usize>().ok().filter(|n| *n > 0);
                    }
                    if r.lost_focus() {
                        if !valid {
                            limit_buf = max_rows.map(|n| n.to_string()).unwrap_or_default();
                        }
                        save_cfg = true;
                    }
                    if let Some(ri) = t.result_sel.filter(|i| *i < t.results.len()) {
                        ui.separator();
                        let busy = t.running;
                        let r = ui.add_enabled(!busy, egui::Button::new(RichText::new("🔄 Recargar resultado").small()))
                            .on_hover_text(format!("F5 · vuelve a ejecutar la sentencia del Resultado {}:\n{}", ri + 1, t.results[ri].data.sql));
                        if r.clicked() {
                            self.actions.push(Action::Reload(t.id));
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (l, c) = t.line_col();
                        ui.label(RichText::new(format!("Ln {l}, Col {c}")).small().weak());
                        ui.menu_button(RichText::new(format!("{} · {}", t.enc.label(), if t.crlf { "CRLF" } else { "LF" })).small(), |ui| {
                            if t.path.is_some() {
                                ui.label(RichText::new("Reabrir con codificación").strong());
                                for e in editor::Enc::ALL {
                                    if ui.button(e.label()).clicked() {
                                        enc_act = Some(EncAct::Reopen(e));
                                        ui.close_menu();
                                    }
                                }
                                ui.separator();
                            }
                            ui.label(RichText::new("Guardar con codificación").strong());
                            for e in editor::Enc::ALL {
                                if ui.radio(t.enc == e, e.label()).clicked() {
                                    enc_act = Some(EncAct::SaveAs(e));
                                    ui.close_menu();
                                }
                            }
                            ui.separator();
                            if ui.button("Corregir caracteres mal convertidos (Ã¡ ➡ á)").clicked() {
                                enc_act = Some(EncAct::Fix);
                                ui.close_menu();
                            }
                        }).response.on_hover_text("Codificación del fichero (clic para cambiarla)");
                        if let Some(p) = &t.path {
                            ui.label(RichText::new(p.display().to_string()).small().weak());
                        }
                    });
                }
            });
        });
            self.limit_buf = limit_buf;
        if self.cfg.max_rows != max_rows || save_cfg {
            self.cfg.max_rows = max_rows;
            config::save(&self.cfg);
        }
        if let (Some(a), Some(t)) = (enc_act, self.tabs.get_mut(self.active)) {
            match a {
                EncAct::Reopen(e) => {
                    if t.dirty {
                        self.toast("Guarda o descarta los cambios antes de reabrir con otra codificación", true);
                    } else if let Some(p) = t.path.clone() {
                        match editor::read_bytes(&p) {
                            Ok(b) => {
                                let text = editor::decode_as(&b, e);
                                t.crlf = text.contains("\r\n");
                                t.text = text.replace("\r\n", "\n");
                                t.enc = e;
                            }
                            Err(err) => self.toast(format!("No se pudo leer: {err}"), true),
                        }
                    }
                }
                EncAct::SaveAs(e) => {
                    if t.enc != e {
                        t.enc = e;
                        t.dirty = true;
                    }
                }
                EncAct::Fix => match editor::fix_mojibake(&t.text) {
                    Some(fixed) => {
                        t.text = fixed;
                        t.dirty = true;
                        if t.enc == editor::Enc::Cp1252 {
                            t.enc = editor::Enc::Utf8;
                        }
                    }
                    None => self.toast("No se encontraron caracteres que corregir", false),
                },
            }
        }
    }

    fn ui_left(&mut self, ctx: &egui::Context) {
        if !self.cfg.show_left {
            return;
        }
        egui::SidePanel::left("left").resizable(true).default_width(220.0).width_range(90.0..=700.0).show(ctx, |ui| {
          // El contenido se dibuja en una zona hija que NO agranda el panel:
          // así el ancho lo decide sólo el usuario al arrastrar el borde.
          fixed_width(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.left_tab, LeftTab::Db, "🗄 BD").on_hover_text("Navegador de base de datos");
                ui.selectable_value(&mut self.left_tab, LeftTab::Files, "📄 SQL").on_hover_text("Ficheros SQL de la carpeta configurada");
            });
            ui.separator();
            match self.left_tab {
                LeftTab::Db => self.ui_nav(ui),
                LeftTab::Files => self.ui_files(ui),
            }
          });
        });
    }

    fn ui_files(&mut self, ui: &mut egui::Ui) {
        // Los botones se colocan primero (desde la derecha) para que nunca queden cortados;
        // el filtro ocupa lo que sobre.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 24.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui.button("📁").on_hover_text("Elegir la carpeta de scripts").clicked() {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.cfg.sql_folder = d.to_string_lossy().into_owned();
                        config::save(&self.cfg);
                        self.actions.push(Action::RefreshFiles);
                    }
                }
                if ui.button("🔄").on_hover_text("Recargar carpeta").clicked() {
                    self.actions.push(Action::RefreshFiles);
                }
                ui.add(egui::TextEdit::singleline(&mut self.file_filter).hint_text("Filtrar…").desired_width(ui.available_width().max(20.0)));
            },
        );
        if self.cfg.sql_folder.is_empty() {
            ui.label(RichText::new("Configura la carpeta de scripts (📁)").weak());
            return;
        }
        ui.add(egui::Label::new(RichText::new(&self.cfg.sql_folder).small().weak()).truncate())
            .on_hover_text(&self.cfg.sql_folder);
        let f = self.file_filter.to_lowercase();
        let items: Vec<&(String, PathBuf)> = self.files.iter().filter(|(r, _)| f.is_empty() || r.to_lowercase().contains(&f)).collect();
        let open: HashSet<&PathBuf> = self.tabs.iter().filter_map(|t| t.path.as_ref()).collect();
        let mut clicked = None;
        let mut to_delete = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, 18.0, items.len(), |ui, range| {
            for (rel, p) in &items[range] {
                let (dir, name) = match rel.rfind('/') {
                    Some(i) => (&rel[..=i], &rel[i + 1..]),
                    None => ("", rel.as_str()),
                };
                let mut job = egui::text::LayoutJob::default();
                let weak = ui.visuals().weak_text_color();
                let strong = if open.contains(p) { ui.visuals().hyperlink_color } else { ui.visuals().text_color() };
                job.append(dir, 0.0, egui::TextFormat { color: weak, ..Default::default() });
                job.append(name, 0.0, egui::TextFormat { color: strong, ..Default::default() });
                let r = ui.add(egui::Label::new(job).truncate().sense(egui::Sense::click()));
                if r.clicked() {
                    clicked = Some(p.clone());
                }
                r.on_hover_text(p.display().to_string()).context_menu(|ui| {
                    if ui.button("Abrir").clicked() {
                        clicked = Some(p.clone());
                        ui.close_menu();
                    }
                    if ui.button("Copiar ruta").clicked() {
                        ui.ctx().copy_text(p.display().to_string());
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button(RichText::new("🗑 Eliminar…").color(Color32::LIGHT_RED)).clicked() {
                        to_delete = Some(p.clone());
                        ui.close_menu();
                    }
                });
            }
        });
        if let Some(p) = clicked {
            self.actions.push(Action::OpenPath(p));
        }
        if to_delete.is_some() {
            self.confirm_delete = to_delete;
        }
    }

    fn ui_nav(&mut self, ui: &mut egui::Ui) {
        ui.add(egui::TextEdit::singleline(&mut self.nav_filter).hint_text("Filtrar objetos…").desired_width(f32::INFINITY));
        let filter = self.nav_filter.to_uppercase();
        let envs: Vec<EnvProfile> = self.cfg.envs.clone();
        let mut acts: Vec<Action> = Vec::new();
        let ctx = ui.ctx().clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if envs.is_empty() && ui.button("➕ Crear un entorno").clicked() {
                self.show_envs = true;
            }
            for e in &envs {
                let id = egui::Id::new(("nav-env", e.id));
                let st = egui::collapsing_header::CollapsingState::load_with_default_open(&ctx, id, false);
                let status = self.conns.get(&e.id).map(|c| &c.status);
                st.show_header(ui, |ui| {
                    ui.label(RichText::new("⚫").color(color(e.color)));
                    let (icon, tip) = match status {
                        Some(ConnStatus::Connected) => ("", String::new()),
                        Some(ConnStatus::Connecting) => (" ⏳", "conectando".into()),
                        Some(ConnStatus::Failed(err)) => (" ⚠", err.clone()),
                        None => (" ○", "desconectado".into()),
                    };
                    let r = ui.add(egui::Label::new(RichText::new(format!("{}{icon}", e.name)).strong()).truncate().sense(egui::Sense::click()));
                    let r = if tip.is_empty() { r } else { r.on_hover_text(tip) };
                    // botones de conexión (sólo icono), alineados a la derecha
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let icon_btn = |ui: &mut egui::Ui, icon: &str, tip: &str| {
                            ui.add(egui::Button::new(icon).small().frame(false)).on_hover_text(tip).clicked()
                        };
                        match status {
                            Some(ConnStatus::Connected) | Some(ConnStatus::Connecting) => {
                                if icon_btn(ui, "⏹", "Desconectar") {
                                    acts.push(Action::Disconnect(e.id));
                                }
                                if icon_btn(ui, "🔄", "Reconectar") {
                                    acts.push(Action::Disconnect(e.id));
                                    acts.push(Action::Connect(e.id));
                                }
                            }
                            _ => {
                                if icon_btn(ui, "🔌", "Conectar") {
                                    acts.push(Action::Connect(e.id));
                                }
                            }
                        }
                    });
                    r.context_menu(|ui| {
                        if ui.button("Nueva pestaña SQL").clicked() {
                            acts.push(Action::NewTab { env: Some(e.id), text: String::new(), title: None, run: false });
                            ui.close_menu();
                        }
                        if ui.button("Conectar / reconectar").clicked() {
                            acts.push(Action::Disconnect(e.id));
                            acts.push(Action::Connect(e.id));
                            ui.close_menu();
                        }
                        if ui.button("Desconectar").clicked() {
                            acts.push(Action::Disconnect(e.id));
                            ui.close_menu();
                        }
                    });
                })
                .body(|ui| {
                    match status {
                        None | Some(ConnStatus::Failed(_)) => {
                            if let Some(ConnStatus::Failed(err)) = status {
                                ui.label(RichText::new(err).small().color(Color32::LIGHT_RED));
                            }
                            if ui.small_button("Conectar").clicked() {
                                acts.push(Action::Connect(e.id));
                            }
                            return;
                        }
                        Some(ConnStatus::Connecting) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("conectando…");
                            });
                            return;
                        }
                        _ => {}
                    }
                    let nav = self.nav.get(&e.id);
                    let Some(schemas) = nav.and_then(|n| n.schemas.as_ref()) else {
                        acts.push(Action::LoadSchemas(e.id));
                        ui.spinner();
                        return;
                    };
                    let me = e.user.to_uppercase();
                    for owner in schemas {
                        let sid = egui::Id::new(("nav-schema", e.id, owner));
                        let open_default = *owner == me;
                        egui::collapsing_header::CollapsingState::load_with_default_open(&ctx, sid, open_default)
                            .show_header(ui, |ui| {
                                let t = RichText::new(owner);
                                ui.label(if *owner == me { t.strong() } else { t });
                            })
                            .body(|ui| {
                                let Some(objs) = nav.and_then(|n| n.objects.get(owner)) else {
                                    acts.push(Action::LoadObjects(e.id, owner.clone()));
                                    ui.spinner();
                                    return;
                                };
                                let mut by_type: Vec<(&str, Vec<&String>)> = Vec::new();
                                for (name, ty) in objs {
                                    if !filter.is_empty() && !name.contains(&filter) {
                                        continue;
                                    }
                                    match by_type.iter_mut().find(|(t, _)| *t == ty.as_str()) {
                                        Some((_, v)) => v.push(name),
                                        None => by_type.push((ty.as_str(), vec![name])),
                                    }
                                }
                                for (ty, names) in by_type {
                                    let tid = egui::Id::new(("nav-type", e.id, owner, ty));
                                    let def_open = !filter.is_empty() || ty == "TABLE";
                                    egui::collapsing_header::CollapsingState::load_with_default_open(&ctx, tid, def_open)
                                        .show_header(ui, |ui| {
                                            ui.label(RichText::new(format!("{} ({})", plural(ty), names.len())).weak());
                                        })
                                        .body(|ui| {
                                            for name in names {
                                                self_nav_object(ui, &ctx, e.id, owner, name, ty, nav, &mut acts);
                                            }
                                        });
                                }
                            });
                    }
                });
            }
        });
        self.actions.extend(acts);
    }

    fn ui_ai(&mut self, ctx: &egui::Context) {
        if !self.cfg.show_ai {
            return;
        }
        egui::SidePanel::right("ai").resizable(true).default_width(380.0).width_range(200.0..=900.0).show(ctx, |ui| {
          fixed_width(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("✨ Asistente IA").strong());
                let cur = self.cfg.ai.get(self.cfg.ai_active).map(|p| p.name.clone()).unwrap_or_else(|| "—".into());
                egui::ComboBox::from_id_salt("ai-profile").selected_text(cur).show_ui(ui, |ui| {
                    for (i, p) in self.cfg.ai.iter().enumerate() {
                        if ui.selectable_label(i == self.cfg.ai_active, format!("{} · {}", p.name, p.model)).clicked() {
                            self.cfg.ai_active = i;
                            config::save(&self.cfg);
                        }
                    }
                });
                if ui.small_button("🗑").on_hover_text("Nueva conversación").clicked() {
                    self.ai.msgs.clear();
                }
            });
            ui.separator();
            let mut insert = None;
            egui::TopBottomPanel::bottom("ai-input").show_inside(ui, |ui| {
                ui.add_space(4.0);
                ui.checkbox(&mut self.ai.include_sql, "Enviar la sentencia actual, el script y sus tablas/relaciones");
                let r = ui.add(
                    egui::TextEdit::multiline(&mut self.ai.input)
                        .hint_text("Pregunta o describe la consulta que necesitas… (Ctrl+Enter envía)")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                let send_key = r.has_focus() && ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter)));
                ui.horizontal_wrapped(|ui| {
                    if self.ai.busy {
                        ui.spinner();
                        ui.label("pensando…");
                    } else {
                        if ui.button("Enviar").clicked() || send_key {
                            self.actions.push(Action::Ai(AiKind::Free));
                        }
                        if ui.button("Explicar").clicked() {
                            self.actions.push(Action::Ai(AiKind::Explain));
                        }
                        if ui.button("Optimizar").clicked() {
                            self.actions.push(Action::Ai(AiKind::Optimize));
                        }
                        if ui.button("Corregir error").clicked() {
                            self.actions.push(Action::Ai(AiKind::FixError));
                        }
                    }
                });
                ui.add_space(4.0);
            });
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                if self.ai.msgs.is_empty() {
                    ui.label(RichText::new("Pide ayuda para escribir, explicar, optimizar o corregir SQL. Se envía la sentencia que estás escribiendo, el script y la estructura de las tablas que usa (columnas, claves primarias y relaciones/FK), leída de la base de datos si la pestaña está conectada.").weak());
                }
                for (role, text) in &self.ai.msgs {
                    let user = role == "user";
                    let shown: &str = if user { text.split(AI_SQL).next().unwrap_or(text).split(AI_SCHEMA).next().unwrap_or(text) } else { text };
                    egui::Frame::none()
                        .fill(if user { ui.visuals().faint_bg_color } else { ui.visuals().extreme_bg_color })
                        .rounding(6.0)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(if user { "Tú" } else { "IA" }).small().strong());
                            for (i, part) in shown.split("```").enumerate() {
                                if i % 2 == 1 {
                                    let code = part.split_once('\n').map(|(_, c)| c).unwrap_or(part);
                                    ui.add(egui::Label::new(RichText::new(code.trim_end()).monospace()).wrap());
                                } else if !part.trim().is_empty() {
                                    ui.add(egui::Label::new(part.trim()).wrap());
                                }
                            }
                            if !user {
                                ui.horizontal(|ui| {
                                    if let Some(sql) = ai::extract_sql(text) {
                                        if ui.small_button("⤵ Insertar SQL en el editor").clicked() {
                                            insert = Some(sql.clone());
                                        }
                                        if ui.small_button("Copiar SQL").clicked() {
                                            ui.ctx().copy_text(sql);
                                        }
                                    }
                                    if ui.small_button("Copiar todo").clicked() {
                                        ui.ctx().copy_text(text.clone());
                                    }
                                });
                            }
                        });
                    ui.add_space(6.0);
                }
            });
            if let Some(s) = insert {
                self.actions.push(Action::InsertText(s));
            }
          });
        });
    }

    fn ui_central(&mut self, ctx: &egui::Context) {
        let mut acts: Vec<Action> = Vec::new();
        let dark = self.cfg.dark;
        let fs = self.cfg.font_size;
        let syntax = *self.cfg.syntax();
        let wrap = self.cfg.word_wrap;
        let gopts = grid::GridOpts { dark, striped: self.cfg.grid_striped, stripe: highlight::c32(self.cfg.stripe()), tx: Default::default() };
        let envs: Vec<(u64, String, [u8; 3], bool)> =
            self.cfg.envs.iter().map(|e| (e.id, e.name.clone(), e.color, e.autocommit)).collect();
        let mut text_changed = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(6.0, 4.0)))
            .show(ctx, |ui| {
                // ---- barra de pestañas (con aspecto de pestaña y reordenables arrastrando)
                let mut new_active = None;
                let mut rects: Vec<egui::Rect> = Vec::new();
                let mut drag_start: Option<usize> = None;
                let editor_bg = highlight::c32(syntax.background);
                let (tab_idle, tab_hover, tab_stroke, txt_idle) = if dark {
                    (Color32::from_rgb(0x2b, 0x2d, 0x32), Color32::from_rgb(0x35, 0x38, 0x3e), Color32::from_rgb(0x3c, 0x3f, 0x46), Color32::from_gray(0xa8))
                } else {
                    (Color32::from_rgb(0xe3, 0xe6, 0xeb), Color32::from_rgb(0xd6, 0xdb, 0xe2), Color32::from_rgb(0xc6, 0xcb, 0xd3), Color32::from_gray(0x55))
                };
                ui.push_id("tabbar", |ui| {
                    egui::ScrollArea::horizontal().auto_shrink([false, true]).drag_to_scroll(false).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            let font = egui::FontId::proportional(13.5);
                            for (i, t) in self.tabs.iter().enumerate() {
                                let env_c = t.env.and_then(|e| envs.iter().find(|x| x.0 == e)).map(|x| color(x.2));
                                let active = i == self.active;
                                let title = format!("{}{}{}", t.title, if t.dirty { " •" } else { "" }, if t.running { " ⏳" } else { "" });
                                let tc = if active { ui.visuals().strong_text_color() } else { txt_idle };
                                let galley = ui.painter().layout_no_wrap(title, font.clone(), tc);
                                let w = galley.size().x + 12.0 + 22.0;
                                let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 27.0), egui::Sense::click_and_drag());
                                rects.push(rect);
                                let close_rect = egui::Rect::from_center_size(egui::pos2(rect.right() - 12.0, rect.center().y + 1.0), egui::vec2(16.0, 16.0));
                                let close = ui.interact(close_rect, ui.id().with(("tab-close", t.id)), egui::Sense::click());
                                if ui.is_rect_visible(rect) {
                                    let fill = if active { editor_bg } else if resp.hovered() || close.hovered() { tab_hover } else { tab_idle };
                                    let rounding = egui::Rounding { nw: 6.0, ne: 6.0, sw: 0.0, se: 0.0 };
                                    let p = ui.painter();
                                    p.rect(rect, rounding, fill, egui::Stroke::new(1.0_f32, if active { tab_stroke.gamma_multiply(1.3) } else { tab_stroke }));
                                    if active {
                                        // une la pestaña activa con el editor (sin borde inferior)
                                        p.line_segment([rect.left_bottom() + egui::vec2(1.0, 0.0), rect.right_bottom() - egui::vec2(1.0, 0.0)], egui::Stroke::new(2.0_f32, fill));
                                    }
                                    if let Some(c) = env_c {
                                        let stripe = egui::Rect::from_min_size(rect.min + egui::vec2(1.0, 0.0), egui::vec2(rect.width() - 2.0, if active { 3.0 } else { 2.0 }));
                                        p.rect_filled(stripe, egui::Rounding { nw: 6.0, ne: 6.0, sw: 0.0, se: 0.0 }, if active { c } else { c.gamma_multiply(0.55) });
                                    }
                                    p.galley(egui::pos2(rect.left() + 10.0, rect.center().y - galley.size().y / 2.0 + 1.0), galley, tc);
                                    if close.hovered() {
                                        p.rect_filled(close_rect, 3.0, ui.visuals().widgets.hovered.bg_fill);
                                    }
                                    let xc = if close.hovered() { ui.visuals().strong_text_color() } else { txt_idle };
                                    p.text(close_rect.center(), egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(14.0), xc);
                                }
                                if close.clicked() {
                                    acts.push(Action::CloseTab(t.id));
                                } else if resp.clicked() {
                                    new_active = Some(i);
                                }
                                if resp.drag_started() {
                                    drag_start = Some(i);
                                }
                                if resp.middle_clicked() {
                                    acts.push(Action::CloseTab(t.id));
                                }
                                let resp = resp.on_hover_text(format!(
                                    "{}\nArrastra la pestaña para cambiarla de sitio",
                                    t.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "sin guardar".into())
                                ));
                                resp.context_menu(|ui| {
                                    if ui.button("Cerrar").clicked() {
                                        acts.push(Action::CloseTab(t.id));
                                        ui.close_menu();
                                    }
                                    if ui.button("Cerrar las demás").clicked() {
                                        for o in self.tabs.iter().filter(|o| o.id != t.id) {
                                            acts.push(Action::CloseTab(o.id));
                                        }
                                        ui.close_menu();
                                    }
                                });
                            }
                            ui.add_space(4.0);
                            if ui.button("+").on_hover_text("Nuevo script (Ctrl+N)").clicked() {
                                acts.push(Action::NewTab { env: None, text: String::new(), title: None, run: false });
                            }
                            // arrastre: marcar dónde caerá la pestaña
                            if let (Some(src), Some(pos)) = (self.drag_tab.or(drag_start), ui.ctx().pointer_interact_pos()) {
                                let target = rects.iter().position(|r| pos.x < r.center().x).unwrap_or(rects.len());
                                if target != src && target != src + 1 && !rects.is_empty() {
                                    let x = if target < rects.len() { rects[target].left() - 2.0 } else { rects[rects.len() - 1].right() + 2.0 };
                                    let y = rects[0].y_range();
                                    ui.painter().line_segment([egui::pos2(x, y.min), egui::pos2(x, y.max)], egui::Stroke::new(2.5_f32, ui.visuals().selection.stroke.color));
                                }
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                            }
                        });
                    });
                });
                if let Some(i) = drag_start {
                    self.drag_tab = Some(i);
                }
                if let Some(src) = self.drag_tab {
                    if !ui.input(|i| i.pointer.primary_down()) {
                        self.drag_tab = None;
                        if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                            let target = rects.iter().position(|r| pos.x < r.center().x).unwrap_or(rects.len());
                            if src < self.tabs.len() && target != src && target != src + 1 {
                                let active_id = self.tabs.get(self.active).map(|t| t.id);
                                let t = self.tabs.remove(src);
                                let dst = if target > src { target - 1 } else { target };
                                self.tabs.insert(dst.min(self.tabs.len()), t);
                                if let Some(id) = active_id {
                                    self.active = self.tabs.iter().position(|t| t.id == id).unwrap_or(0);
                                }
                                self.session_dirty = true;
                            }
                        }
                    }
                }
                if let Some(i) = new_active {
                    self.active = i;
                }
                if self.tabs.is_empty() {
                    return;
                }
                self.active = self.active.min(self.tabs.len() - 1);
                let tab = &mut self.tabs[self.active];
                let conn = tab.env.and_then(|e| self.conns.get(&e));
                let txinfo = grid::TxInfo {
                    connected: matches!(conn.map(|c| &c.status), Some(ConnStatus::Connected)),
                    autocommit: conn.map_or(false, |c| c.autocommit),
                    pending: conn.map_or(false, |c| c.pending),
                };
                let empty_objs = HashMap::new();
                let empty_cols = HashMap::new();
                let nav = tab.env.and_then(|e| self.nav.get(&e));
                let meta = crate::complete::Meta {
                    user: tab.env.and_then(|e| self.cfg.envs.iter().find(|x| x.id == e)).map(|e| e.user.to_uppercase()).unwrap_or_default(),
                    schemas: nav.and_then(|n| n.schemas.as_deref()).unwrap_or(&[]),
                    objects: nav.map_or(&empty_objs, |n| &n.objects),
                    cols: nav.map_or(&empty_cols, |n| &n.ac_cols),
                };

                // ---- barra de herramientas de la pestaña
                ui.horizontal(|ui| {
                    let cur = tab.env.and_then(|e| envs.iter().find(|x| x.0 == e));
                    let text = match cur {
                        Some((_, n, c, _)) => RichText::new(format!("⚫ {n}")).color(color(*c)),
                        None => RichText::new("(sin entorno)").weak(),
                    };
                    egui::ComboBox::from_id_salt(("env-combo", tab.id)).selected_text(text).width(170.0).show_ui(ui, |ui| {
                        for (n, (id, name, c, _)) in envs.iter().enumerate() {
                            let label = RichText::new(format!("⚫ {name}   Alt+{}", n + 1)).color(color(*c));
                            if ui.selectable_label(tab.env == Some(*id), label).clicked() {
                                acts.push(Action::SetTabEnv(tab.id, Some(*id)));
                            }
                        }
                    });
                    match conn.map(|c| &c.status) {
                        Some(ConnStatus::Connected) => {
                            ui.label(RichText::new("✔").color(Color32::from_rgb(0x4a, 0xa3, 0x5a))).on_hover_text("Conectado");
                        }
                        Some(ConnStatus::Connecting) => {
                            ui.spinner();
                        }
                        Some(ConnStatus::Failed(e)) => {
                            ui.label(RichText::new("⚠").color(Color32::LIGHT_RED)).on_hover_text(e);
                        }
                        None => {}
                    }
                    ui.separator();
                    if tab.running {
                        if ui.button(icon_text(ui, "⏹", BtnColors::new(dark).red, "Cancelar")).clicked() {
                            acts.push(Action::Cancel(tab.id));
                        }
                        ui.spinner();
                        ui.label(RichText::new(format!("{:.1} s", tab.run_started.elapsed().as_secs_f32())).weak());
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                    } else {
                        let pal = BtnColors::new(dark);
                        if ui.button(icon_text(ui, "▶", pal.green, "Ejecutar")).on_hover_text("Ctrl+Enter · sentencia bajo el cursor o selección, en la pestaña de resultados actual").clicked() {
                            acts.push(Action::Run(tab.id, RunMode::Statement));
                        }
                        if ui.button(icon_text(ui, "▶+", pal.blue, "Nueva pestaña")).on_hover_text("Ctrl+Shift+Enter · igual, pero en una pestaña de resultados nueva").clicked() {
                            acts.push(Action::Run(tab.id, RunMode::NewTab));
                        }
                        if ui.button(icon_text(ui, "⏩", pal.purple, "Script")).on_hover_text("Alt+X · todo el script").clicked() {
                            acts.push(Action::Run(tab.id, RunMode::Script));
                        }
                    }
                    ui.separator();
                    ui.checkbox(&mut tab.dbms_output, "DBMS_OUTPUT");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.selectable_label(tab.find.open, "🔍").on_hover_text("Buscar/reemplazar (Ctrl+F / Ctrl+H)").clicked() {
                            tab.find.open = !tab.find.open;
                            tab.find.focus = tab.find.open;
                        }
                        // transacción (de derecha a izquierda: Rollback, Commit, Auto-commit)
                        if let Some(env) = tab.env {
                            ui.separator();
                            let pal = BtnColors::new(dark);
                            let ac = conn.map(|c| c.autocommit).or_else(|| envs.iter().find(|x| x.0 == env).map(|x| x.3)).unwrap_or(false);
                            let pending = conn.map_or(false, |c| c.pending);
                            if ui.add_enabled(!ac && conn.is_some(), egui::Button::new(icon_text(ui, "✖", pal.red, "Rollback")))
                                .on_hover_text("Deshacer los cambios de la transacción")
                                .clicked()
                            {
                                acts.push(Action::Rollback(env));
                            }
                            let commit = if pending {
                                let mut j = egui::text::LayoutJob::default();
                                j.append("✔ ", 0.0, egui::TextFormat { color: pal.green, font_id: egui::TextStyle::Button.resolve(ui.style()), ..Default::default() });
                                j.append("Commit", 0.0, egui::TextFormat { color: pal.orange, font_id: egui::TextStyle::Button.resolve(ui.style()), ..Default::default() });
                                egui::WidgetText::from(j)
                            } else {
                                icon_text(ui, "✔", pal.green, "Commit")
                            };
                            if ui.add_enabled(!ac && conn.is_some(), egui::Button::new(commit))
                                .on_hover_text(if pending { "Hay cambios sin confirmar: confirmar la transacción" } else { "Confirmar la transacción" })
                                .clicked()
                            {
                                acts.push(Action::Commit(env));
                            }
                            let mut v = ac;
                            if ui.toggle_value(&mut v, if ac { "Auto-commit" } else { "Commit manual" })
                                .on_hover_text("Activar/desactivar auto-commit para este entorno")
                                .changed()
                            {
                                acts.push(Action::SetAutocommit(env, v));
                            }
                        }
                    });
                });
                // franja de color del entorno (para no confundir PRO con DEV)
                if let Some((_, _, c, _)) = tab.env.and_then(|e| envs.iter().find(|x| x.0 == e)) {
                    let r = ui.available_rect_before_wrap();
                    let line = egui::Rect::from_min_size(r.min, egui::vec2(r.width(), 2.0));
                    ui.painter().rect_filled(line, 0.0, color(*c));
                    ui.add_space(3.0);
                }

                // ---- resultados (panel inferior redimensionable)
                let tab_id = tab.id;
                if self.cfg.show_results {
                egui::TopBottomPanel::bottom("results")
                    .resizable(true)
                    .default_height(320.0)
                    .min_height(60.0)
                    .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(0.0, 4.0)))
                    .show_inside(ui, |ui| {
                        ui.horizontal(|ui| {
                            let mut close_res = None;
                            for i in 0..tab.results.len() {
                                let rv = &tab.results[i];
                                let label = format!("Resultado {}{}", i + 1, if rv.pending() > 0 { " *" } else { "" });
                                let r = ui.selectable_label(tab.result_sel == Some(i), label).on_hover_text(&rv.data.sql);
                                if r.clicked() {
                                    tab.result_sel = Some(i);
                                }
                                if r.middle_clicked() {
                                    close_res = Some(i);
                                }
                                if ui.add(egui::Button::new(RichText::new("×").small()).frame(false)).on_hover_text("Cerrar resultado").clicked() {
                                    close_res = Some(i);
                                }
                                ui.add_space(4.0);
                            }
                            if let Some(i) = close_res {
                                if tab.results[i].pending() == 0 {
                                    tab.results.remove(i);
                                    tab.result_sel = match tab.result_sel {
                                        Some(s) if s > i => Some(s - 1),
                                        Some(s) if s == i => if tab.results.is_empty() { None } else { Some(i.min(tab.results.len() - 1)) },
                                        other => other,
                                    };
                                }
                            }
                            let errs = tab.log.iter().filter(|l| l.kind == LogKind::Err).count();
                            let label = if errs > 0 {
                                RichText::new(format!("Salida ({errs} ⚠)")).color(Color32::LIGHT_RED)
                            } else {
                                RichText::new("Salida")
                            };
                            if ui.selectable_label(tab.result_sel.is_none(), label).clicked() {
                                tab.result_sel = None;
                            }
                        });
                        ui.separator();
                        match tab.result_sel {
                            Some(i) if i < tab.results.len() => {
                                if let Some(a) = grid::show(ui, &mut tab.results[i], &grid::GridOpts { tx: txinfo, ..gopts }) {
                                    acts.push(Action::Grid(tab_id, i, a));
                                }
                            }
                            _ => {
                                ui.horizontal(|ui| {
                                    if ui.small_button("Limpiar").clicked() {
                                        tab.log.clear();
                                    }
                                    if ui.small_button("Copiar").clicked() {
                                        let all: Vec<&str> = tab.log.iter().map(|l| l.text.as_str()).collect();
                                        ui.ctx().copy_text(all.join("\n"));
                                    }
                                });
                                egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                                    for l in &tab.log {
                                        let c = match l.kind {
                                            LogKind::Info => ui.visuals().weak_text_color(),
                                            LogKind::Ok => ui.visuals().text_color(),
                                            LogKind::Err => Color32::from_rgb(0xe5, 0x53, 0x4b),
                                            LogKind::Output => Color32::from_rgb(0x4a, 0xa3, 0xd8),
                                        };
                                        ui.add(egui::Label::new(RichText::new(&l.text).monospace().color(c)).wrap());
                                    }
                                });
                            }
                        }
                    });
                }

                // ---- editor
                egui::CentralPanel::default().frame(egui::Frame::none()).show_inside(ui, |ui| {
                    let out = editor::editor_ui(ui, tab, &syntax, wrap, fs, &meta);
                    text_changed = out.changed;
                    if let (Some(name), Some(env)) = (out.describe.clone(), tab.env) {
                        acts.push(Action::Describe(env, name));
                    }
                    if let Some((stmts, new_tab)) = out.run {
                        acts.push(Action::RunStmts(tab_id, stmts, if new_tab { Target::Append } else { Target::Current }));
                    }
                    if let (Some(env), false) = (tab.env, out.needs.is_empty()) {
                        acts.push(Action::AcNeed(env, out.needs));
                    }
                });
            });
        if text_changed {
            self.session_dirty = true;
        }
        self.actions.extend(acts);
    }

    fn ui_windows(&mut self, ctx: &egui::Context) {
        // ---- confirmar eliminación de un fichero .sql
        if let Some(p) = self.confirm_delete.clone() {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let open_tab = self.tabs.iter().position(|t| t.path.as_ref() == Some(&p));
            let mut decision: Option<bool> = None;
            egui::Window::new("Eliminar fichero")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(RichText::new(format!("¿Seguro que quieres eliminar «{name}»?")).strong());
                    ui.label(RichText::new(p.display().to_string()).small().weak());
                    ui.add_space(4.0);
                    ui.label(if cfg!(windows) { "Se moverá a la Papelera de reciclaje (se puede recuperar desde allí)." } else { "Se moverá a la papelera." });
                    if let Some(i) = open_tab {
                        let dirty = self.tabs[i].dirty;
                        ui.label(RichText::new(if dirty {
                            "Está abierto con cambios sin guardar: la pestaña seguirá abierta como un script sin guardar."
                        } else {
                            "Está abierto en una pestaña: se cerrará."
                        }).color(Color32::from_rgb(0xe0, 0x9b, 0x2d)));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("🗑 Eliminar").color(Color32::LIGHT_RED)).clicked() {
                            decision = Some(true);
                        }
                        if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            decision = Some(false);
                        }
                    });
                });
            match decision {
                Some(true) => {
                    self.confirm_delete = None;
                    match crate::recycle::to_trash(&p) {
                        Ok(()) => {
                            if let Some(i) = self.tabs.iter().position(|t| t.path.as_ref() == Some(&p)) {
                                if self.tabs[i].dirty {
                                    self.tabs[i].path = None;
                                } else {
                                    let id = self.tabs[i].id;
                                    self.actions.push(Action::ForceCloseTab(id));
                                }
                            }
                            self.toast(format!("«{name}» enviado a la papelera"), false);
                            self.actions.push(Action::RefreshFiles);
                        }
                        Err(e) => self.toast(format!("No se pudo eliminar «{name}»: {e}"), true),
                    }
                }
                Some(false) => self.confirm_delete = None,
                None => {}
            }
        }

        // ---- fichas de tabla y visores de contenido
        let mut vacts = Vec::new();
        for w in &mut self.table_wins {
            let env = w.env;
            let mut a = Vec::new();
            viewers::table_window(ctx, w, &mut a);
            vacts.extend(a.into_iter().map(|x| (env, x)));
        }
        self.table_wins.retain(|w| w.open);
        let prog = self.cfg.external_editor.clone();
        for w in &mut self.lob_wins {
            let mut a = Vec::new();
            viewers::lob_window(ctx, w, &prog, &mut a);
            vacts.extend(a.into_iter().map(|x| (0, x)));
        }
        self.lob_wins.retain(|w| w.open);
        for (env, a) in vacts {
            match a {
                viewers::ViewerAct::SelectAll(full) => self.actions.push(Action::NewTab {
                    env: Some(env),
                    text: format!("SELECT * FROM {full}"),
                    title: Some(full.rsplit('.').next().unwrap_or(&full).to_string()),
                    run: true,
                }),
                viewers::ViewerAct::Ddl(o, n, k) => self.actions.push(Action::Ddl(env, o, n, k)),
                viewers::ViewerAct::Toast(t, e) => self.toast(t, e),
            }
        }

        // ---- contraseña
        if let Some(pp) = &mut self.pw_prompt {
            let name = self.cfg.envs.iter().find(|e| e.id == pp.env).map(|e| format!("{}@{}", e.user, e.tns_alias)).unwrap_or_default();
            let mut ok = false;
            let mut cancel = false;
            egui::Window::new("Contraseña").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(format!("Contraseña para {name}"));
                let r = ui.add(egui::TextEdit::singleline(&mut pp.pw).password(true).desired_width(260.0));
                r.request_focus();
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    ok = true;
                }
                ui.horizontal(|ui| {
                    if ui.button("Conectar").clicked() {
                        ok = true;
                    }
                    if ui.button("Cancelar").clicked() {
                        cancel = true;
                    }
                });
            });
            if ok {
                let pp = self.pw_prompt.take().unwrap();
                self.session_pw.insert(pp.env, pp.pw);
                self.ensure_conn(pp.env, None);
                if let Some(a) = pp.then {
                    self.actions.push(a);
                }
            } else if cancel {
                self.pw_prompt = None;
            }
        }

        // ---- confirmar cierre de pestaña
        if let Some(id) = self.confirm_close_tab {
            let title = self.tabs.iter().find(|t| t.id == id).map(|t| t.title.clone()).unwrap_or_default();
            egui::Window::new("Cambios sin guardar").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(format!("¿Guardar los cambios de «{title}»?"));
                ui.horizontal(|ui| {
                    if ui.button("Guardar").clicked() {
                        self.actions.push(Action::Save(id));
                        self.actions.push(Action::ForceCloseTab(id));
                        self.confirm_close_tab = None;
                    }
                    if ui.button("No guardar").clicked() {
                        self.actions.push(Action::ForceCloseTab(id));
                        self.confirm_close_tab = None;
                    }
                    if ui.button("Cancelar").clicked() {
                        self.confirm_close_tab = None;
                    }
                });
            });
        }

        // ---- confirmar salida con transacciones pendientes
        if self.confirm_exit {
            let pend: Vec<(u64, String)> = self
                .conns
                .iter()
                .filter(|(_, c)| c.pending)
                .map(|(id, _)| (*id, self.env(*id).map(|e| e.name.clone()).unwrap_or_default()))
                .collect();
            egui::Window::new("Transacciones pendientes").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label("Hay cambios sin confirmar en:");
                for (_, n) in &pend {
                    ui.label(RichText::new(format!("• {n}")).strong());
                }
                ui.horizontal(|ui| {
                    if ui.button("Commit y salir").clicked() {
                        for (id, _) in &pend {
                            self.send(*id, Req::Commit);
                        }
                        self.exit(ctx);
                    }
                    if ui.button("Rollback y salir").clicked() {
                        for (id, _) in &pend {
                            self.send(*id, Req::Rollback);
                        }
                        self.exit(ctx);
                    }
                    if ui.button("Cancelar").clicked() {
                        self.confirm_exit = false;
                    }
                });
            });
        }

        if self.show_envs {
            self.ui_envs(ctx);
        }
        if self.show_settings {
            self.ui_settings(ctx);
        }

        // ---- avisos
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.err { 8 } else { 4 }));
        if !self.toasts.is_empty() {
            egui::Area::new(egui::Id::new("toasts")).anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -32.0]).show(ctx, |ui| {
                for t in &self.toasts {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(420.0);
                        let c = if t.err { Color32::from_rgb(0xe5, 0x53, 0x4b) } else { ui.visuals().text_color() };
                        ui.add(egui::Label::new(RichText::new(&t.text).color(c)).wrap());
                    });
                }
            });
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn exit(&mut self, ctx: &egui::Context) {
        self.allow_exit = true;
        self.confirm_exit = false;
        self.save_session();
        config::save(&self.cfg);
        // dar tiempo a que los hilos procesen COMMIT/ROLLBACK
        for c in self.conns.values() {
            c.handle.send(Req::Disconnect);
        }
        std::thread::sleep(Duration::from_millis(300));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn ui_envs(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut save = false;
        let mut connect = None;
        egui::Window::new("Entornos (conexiones)").open(&mut open).default_width(620.0).show(ctx, |ui| {
            if let Some(e) = &self.tns_err {
                ui.label(RichText::new(format!("tnsnames.ora: {e}")).color(Color32::LIGHT_RED));
            } else {
                ui.label(RichText::new(format!("{} alias leídos de {}", self.tns.len(), self.cfg.tnsnames_path)).small().weak());
            }
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(180.0);
                    for (i, e) in self.cfg.envs.iter().enumerate() {
                        if ui.selectable_label(self.env_sel == i, RichText::new(format!("⚫ {}", e.name)).color(color(e.color))).clicked() {
                            self.env_sel = i;
                        }
                    }
                    ui.separator();
                    if ui.button("➕ Nuevo").clicked() {
                        let id = self.cfg.envs.iter().map(|e| e.id).max().unwrap_or(0) + 1;
                        self.cfg.envs.push(EnvProfile { id, ..Default::default() });
                        self.env_sel = self.cfg.envs.len() - 1;
                    }
                    if !self.cfg.envs.is_empty() && ui.button("🗑 Eliminar").clicked() {
                        let i = self.env_sel.min(self.cfg.envs.len() - 1);
                        self.cfg.envs.remove(i);
                        self.env_sel = 0;
                        save = true;
                    }
                    ui.label(RichText::new("El orden define Alt+1…9").small().weak());
                });
                ui.separator();
                if self.cfg.envs.is_empty() {
                    ui.label("Crea un entorno: elige un alias del tnsnames.ora y el usuario.");
                    return;
                }
                let i = self.env_sel.min(self.cfg.envs.len() - 1);
                let aliases: Vec<(String, String)> = self.tns.iter().map(|t| (t.alias.clone(), format!("{} · {}", t.host, t.service))).collect();
                let e = &mut self.cfg.envs[i];
                egui::Grid::new("env-form").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("Nombre");
                    ui.text_edit_singleline(&mut e.name);
                    ui.end_row();
                    ui.label("Alias TNS");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut e.tns_alias).desired_width(160.0).hint_text("alias o host:puerto/servicio"));
                        egui::ComboBox::from_id_salt("tns-pick").selected_text("⏷").width(30.0).show_ui(ui, |ui| {
                            for (a, d) in &aliases {
                                if ui.selectable_label(e.tns_alias.eq_ignore_ascii_case(a), format!("{a}   {d}")).clicked() {
                                    e.tns_alias = a.clone();
                                    if e.name == "Nuevo entorno" {
                                        e.name = a.clone();
                                    }
                                }
                            }
                        });
                    });
                    ui.end_row();
                    ui.label("Usuario");
                    ui.text_edit_singleline(&mut e.user);
                    ui.end_row();
                    ui.label("Contraseña");
                    ui.add(egui::TextEdit::singleline(&mut e.password).password(true).hint_text("vacía = se pide al conectar"));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut e.save_password, "Guardar contraseña (texto plano en el perfil de usuario)");
                    ui.end_row();
                    ui.label("Color");
                    ui.horizontal(|ui| {
                        ui.color_edit_button_srgb(&mut e.color);
                        for (c, n) in [([0x4a, 0xa3, 0x5a], "DEV"), ([0xe0, 0x9b, 0x2d], "PRE"), ([0xe5, 0x53, 0x4b], "PRO"), ([0x3b, 0x82, 0xf6], "—")] {
                            if ui.small_button(RichText::new(n).color(color(c))).clicked() {
                                e.color = c;
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut e.autocommit, "Auto-commit por defecto");
                    ui.end_row();
                });
                ui.horizontal(|ui| {
                    if ui.button("💾 Guardar").clicked() {
                        save = true;
                    }
                    if ui.button("🔌 Guardar y conectar").clicked() {
                        save = true;
                        connect = Some(e.id);
                    }
                });
            });
        });
        if save {
            config::save(&self.cfg);
        }
        if let Some(id) = connect {
            self.actions.push(Action::Disconnect(id));
            self.actions.push(Action::Connect(id));
            if let Some(t) = self.tabs.get_mut(self.active) {
                if t.env.is_none() {
                    t.env = Some(id);
                }
            }
        }
        if !open {
            config::save(&self.cfg);
            self.show_envs = false;
        }
    }

    fn ui_settings(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut reload_tns = false;
        let mut reload_files = false;
        egui::Window::new("Ajustes").open(&mut open).default_width(640.0).vscroll(true).max_height(ctx.screen_rect().height() - 80.0).show(ctx, |ui| {
            ui.heading("Oracle");
            egui::Grid::new("set-ora").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("tnsnames.ora");
                ui.horizontal(|ui| {
                    if ui.add(egui::TextEdit::singleline(&mut self.cfg.tnsnames_path).desired_width(380.0)).lost_focus() {
                        reload_tns = true;
                    }
                    if ui.button("…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("tnsnames", &["ora"]).pick_file() {
                            self.cfg.tnsnames_path = p.to_string_lossy().into_owned();
                            reload_tns = true;
                        }
                    }
                });
                ui.end_row();
                ui.label("Cliente Oracle (32 bits)");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.oracle_client_dir).desired_width(380.0).hint_text("carpeta con oci.dll (vacío = usar PATH)"));
                    if ui.button("…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            self.cfg.oracle_client_dir = p.to_string_lossy().into_owned();
                        }
                    }
                });
                ui.end_row();
                ui.label("");
                ui.label(RichText::new("El cliente Oracle se carga en la primera conexión: si lo cambias, reinicia Queries.").small().weak());
                ui.end_row();
                ui.label("Editor externo (textos largos)");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.external_editor).desired_width(380.0).hint_text("p. ej. C:\\Program Files\\Notepad++\\notepad++.exe (vacío = Bloc de notas)"));
                    if ui.button("…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("Programa", &["exe"]).pick_file() {
                            self.cfg.external_editor = p.to_string_lossy().into_owned();
                        }
                    }
                });
                ui.end_row();
                ui.label("Carpeta de scripts SQL");
                ui.horizontal(|ui| {
                    if ui.add(egui::TextEdit::singleline(&mut self.cfg.sql_folder).desired_width(380.0)).lost_focus() {
                        reload_files = true;
                    }
                    if ui.button("…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            self.cfg.sql_folder = p.to_string_lossy().into_owned();
                            reload_files = true;
                        }
                    }
                });
                ui.end_row();
            });
            ui.separator();
            ui.heading("Apariencia");
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.cfg.dark, true, "Oscuro");
                ui.radio_value(&mut self.cfg.dark, false, "Claro");
                ui.separator();
                ui.label("Tamaño de fuente del editor");
                ui.add(egui::DragValue::new(&mut self.cfg.font_size).range(9.0..=28.0).speed(0.2));
            });
            ui.checkbox(&mut self.cfg.word_wrap, "Ajuste de línea en el editor (sin scroll horizontal) · Alt+Z");
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.cfg.grid_striped, "Filas alternas en los resultados");
                let dark = self.cfg.dark;
                let c = if dark { &mut self.cfg.stripe_dark } else { &mut self.cfg.stripe_light };
                ui.add_enabled_ui(self.cfg.grid_striped, |ui| {
                    ui.color_edit_button_srgb(c);
                    ui.label(RichText::new(format!("color (tema {})", if dark { "oscuro" } else { "claro" })).small().weak());
                });
            });
            egui::CollapsingHeader::new(format!("Colores del editor (tema {})", if self.cfg.dark { "oscuro" } else { "claro" }))
                .default_open(false)
                .show(ui, |ui| {
                    let dark = self.cfg.dark;
                    let fs = self.cfg.font_size;
                    let colors = if dark { &mut self.cfg.syntax_dark } else { &mut self.cfg.syntax_light };
                    egui::Grid::new("syntax-colors").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                        for (label, c) in colors.fields_mut() {
                            ui.color_edit_button_srgb(c);
                            ui.label(label);
                            ui.end_row();
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Restaurar colores por defecto").clicked() {
                            *colors = if dark { highlight::SyntaxColors::dark() } else { highlight::SyntaxColors::light() };
                        }
                    });
                    ui.label(RichText::new("Vista previa:").small().weak());
                    let sample = "-- empleados por departamento\nSELECT e.ename, NVL(e.comm, 0) AS comision, \"Total\"\n  FROM hr.emp e JOIN dept d ON d.deptno = e.deptno\n WHERE e.sal > 1500 AND d.loc = 'MADRID' AND e.job = :puesto;";
                    let job = highlight::layout_job(sample, colors, fs);
                    egui::Frame::none().fill(highlight::c32(colors.background)).inner_margin(6.0).rounding(4.0).show(ui, |ui| {
                        ui.label(job);
                    });
                });
            ui.separator();
            ui.heading("Inteligencia artificial");
            ui.label(RichText::new("Las claves se guardan en el fichero de configuración de tu usuario.").small().weak());
            let mut remove = None;
            for (i, p) in self.cfg.ai.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        egui::Grid::new("ai-form").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                            ui.label("Nombre");
                            ui.horizontal(|ui| {
                                ui.text_edit_singleline(&mut p.name);
                                if ui.small_button("🗑").clicked() {
                                    remove = Some(i);
                                }
                            });
                            ui.end_row();
                            ui.label("Proveedor");
                            let before = p.provider;
                            egui::ComboBox::from_id_salt("prov").selected_text(p.provider.label()).width(300.0).show_ui(ui, |ui| {
                                for pr in AiProvider::ALL {
                                    ui.selectable_value(&mut p.provider, pr, pr.label());
                                }
                            });
                            if before != p.provider {
                                p.model = p.provider.default_model().to_string();
                                p.base_url.clear();
                            }
                            ui.end_row();
                            ui.label("Modelo");
                            ui.text_edit_singleline(&mut p.model);
                            ui.end_row();
                            if !matches!(p.provider, AiProvider::Ollama) {
                                ui.label("API key");
                                ui.add(egui::TextEdit::singleline(&mut p.api_key).password(true).desired_width(300.0));
                                ui.end_row();
                            }
                            ui.label("URL base");
                            ui.add(egui::TextEdit::singleline(&mut p.base_url).hint_text(p.provider.default_url()).desired_width(300.0));
                            ui.end_row();
                        });
                    });
                });
            }
            if let Some(i) = remove {
                self.cfg.ai.remove(i);
                self.cfg.ai_active = 0;
            }
            if ui.button("➕ Añadir proveedor").clicked() {
                self.cfg.ai.push(AiProfile::default());
            }
        });
        if reload_tns {
            self.actions.push(Action::ReloadTns);
            self.apply_oracle_env();
        }
        if reload_files {
            self.actions.push(Action::RefreshFiles);
        }
        if !open {
            self.apply_oracle_env();
            config::save(&self.cfg);
            self.show_settings = false;
        }
    }
}

fn plural(ty: &str) -> String {
    match ty {
        "TABLE" => "Tablas".into(),
        "VIEW" => "Vistas".into(),
        "MATERIALIZED VIEW" => "Vistas materializadas".into(),
        "SEQUENCE" => "Secuencias".into(),
        "PROCEDURE" => "Procedimientos".into(),
        "FUNCTION" => "Funciones".into(),
        "PACKAGE" => "Paquetes".into(),
        "TRIGGER" => "Triggers".into(),
        "SYNONYM" => "Sinónimos".into(),
        "TYPE" => "Tipos".into(),
        t => t.to_string(),
    }
}

/// Un objeto del navegador (tabla/vista desplegable con columnas, o un objeto simple).
#[allow(clippy::too_many_arguments)]
fn self_nav_object(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    env: u64,
    owner: &str,
    name: &str,
    ty: &str,
    nav: Option<&NavState>,
    acts: &mut Vec<Action>,
) {
    let full = format!("{owner}.{name}");
    let menu = |r: egui::Response, acts: &mut Vec<Action>| {
        let is_rel = matches!(ty, "TABLE" | "VIEW" | "MATERIALIZED VIEW" | "SYNONYM");
        if r.clicked() && is_rel && r.ctx.input(|i| i.modifiers.command) {
            acts.push(Action::Describe(env, full.clone()));
        }
        let r = if is_rel { r.on_hover_text("Ctrl+clic: ver definición · doble clic: ver datos") } else { r };
        if r.double_clicked() && is_rel {
            acts.push(Action::NewTab { env: Some(env), text: format!("SELECT * FROM {full}"), title: Some(name.to_string()), run: true });
        }
        r.context_menu(|ui| {
            if matches!(ty, "TABLE" | "VIEW" | "MATERIALIZED VIEW" | "SYNONYM") && ui.button("Ver datos (nueva pestaña)").clicked() {
                acts.push(Action::NewTab { env: Some(env), text: format!("SELECT * FROM {full}"), title: Some(name.to_string()), run: true });
                ui.close_menu();
            }
            if matches!(ty, "TABLE" | "VIEW" | "MATERIALIZED VIEW" | "SYNONYM") && ui.button("Ver definición (Ctrl+clic)").clicked() {
                acts.push(Action::Describe(env, full.clone()));
                ui.close_menu();
            }
            if ui.button("Insertar nombre en el editor").clicked() {
                acts.push(Action::InsertText(full.clone()));
                ui.close_menu();
            }
            if ui.button("Copiar nombre").clicked() {
                ui.ctx().copy_text(full.clone());
                ui.close_menu();
            }
            if ty != "SYNONYM" && ui.button("Ver DDL").clicked() {
                acts.push(Action::Ddl(env, owner.to_string(), name.to_string(), ty.to_string()));
                ui.close_menu();
            }
        });
    };
    if matches!(ty, "TABLE" | "VIEW" | "MATERIALIZED VIEW") {
        let id = egui::Id::new(("nav-obj", env, owner, name));
        egui::collapsing_header::CollapsingState::load_with_default_open(ctx, id, false)
            .show_header(ui, |ui| {
                let r = ui.add(egui::Label::new(name).sense(egui::Sense::click()));
                menu(r, acts);
            })
            .body(|ui| match nav.and_then(|n| n.columns.get(&(owner.to_string(), name.to_string()))) {
                Some(cols) => {
                    for c in cols {
                        ui.horizontal(|ui| {
                            let r = ui.add(egui::Label::new(RichText::new(&c.name).small()).sense(egui::Sense::click()));
                            if r.double_clicked() {
                                acts.push(Action::InsertText(c.name.clone()));
                            }
                            ui.label(RichText::new(format!("{}{}", c.data_type, if c.nullable { "" } else { " NOT NULL" })).small().weak());
                        });
                    }
                }
                None => {
                    acts.push(Action::LoadColumns(env, owner.to_string(), name.to_string()));
                    ui.spinner();
                }
            });
    } else {
        let r = ui.add(egui::Label::new(name).sense(egui::Sense::click()));
        menu(r, acts);
    }
}

fn preview(sql: &str) -> String {
    let one: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 120 {
        format!("{}…", one.chars().take(120).collect::<String>())
    } else {
        one
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_theme(ctx);
        self.poll_db();
        self.shortcuts(ctx);

        // Cierre de la ventana: guardar sesión y avisar de transacciones pendientes
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_exit {
            if self.conns.values().any(|c| c.pending) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm_exit = true;
            } else {
                self.save_session();
                config::save(&self.cfg);
            }
        }

        self.ui_menu(ctx);
        self.ui_status(ctx);
        self.ui_left(ctx);
        self.ui_ai(ctx);
        self.ui_central(ctx);
        self.ui_windows(ctx);
        self.process_actions();

        // Autoguardado de la sesión (contenido de pestañas sin guardar) cada 20 s
        if self.session_dirty && self.last_session_save.elapsed() > Duration::from_secs(20) {
            self.save_session();
        }
        if self.session_dirty {
            ctx.request_repaint_after(Duration::from_secs(21));
        }
    }
}

#[derive(Clone, Copy)]
enum EncAct {
    Reopen(editor::Enc),
    SaveAs(editor::Enc),
    Fix,
}

const AI_SQL: &str = "\n\n--- Contexto del editor ---";
const AI_SCHEMA: &str = "\n\n--- Estructura de la base de datos (columnas, PK y relaciones FK) ---";

/// Dibuja `f` ocupando exactamente el espacio disponible, sin que su contenido
/// pueda ensanchar el contenedor (lo que sobresalga se recorta).
fn fixed_width(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    let rect = ui.available_rect_before_wrap();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    f(&mut child);
    ui.advance_cursor_after_rect(rect);
}


/// Colores de los iconos de los botones, legibles en tema oscuro y claro.
struct BtnColors {
    green: Color32,
    blue: Color32,
    purple: Color32,
    red: Color32,
    orange: Color32,
}

impl BtnColors {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                green: Color32::from_rgb(0x5c, 0xc8, 0x6e),
                blue: Color32::from_rgb(0x5a, 0xa9, 0xf0),
                purple: Color32::from_rgb(0xb3, 0x8a, 0xf2),
                red: Color32::from_rgb(0xf0, 0x6a, 0x63),
                orange: Color32::from_rgb(0xf0, 0xa8, 0x3c),
            }
        } else {
            Self {
                green: Color32::from_rgb(0x1e, 0x8a, 0x3a),
                blue: Color32::from_rgb(0x1a, 0x6f, 0xd1),
                purple: Color32::from_rgb(0x7b, 0x3f, 0xc9),
                red: Color32::from_rgb(0xc8, 0x32, 0x2b),
                orange: Color32::from_rgb(0xb8, 0x6a, 0x00),
            }
        }
    }
}

/// Texto de botón con el icono en color y la etiqueta con el color normal.
fn icon_text(ui: &egui::Ui, icon: &str, c: Color32, label: &str) -> egui::WidgetText {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let mut j = egui::text::LayoutJob::default();
    j.append(icon, 0.0, egui::TextFormat { color: c, font_id: font.clone(), ..Default::default() });
    j.append(&format!(" {label}"), 0.0, egui::TextFormat { color: ui.visuals().text_color(), font_id: font, ..Default::default() });
    egui::WidgetText::from(j)
}
