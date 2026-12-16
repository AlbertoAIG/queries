//! Autocompletado: columnas de las tablas de la sentencia (con alias),
//! tablas del esquema, esquemas y palabras clave.

use crate::db::ColDesc;
use crate::highlight;
use crate::sqlsplit;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Column,
    Alias,
    Table,
    Schema,
    Keyword,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub insert: String,
    pub detail: String,
    pub kind: Kind,
}

/// Metadatos disponibles (ya cargados) del entorno de la pestaña.
pub struct Meta<'a> {
    /// Usuario conectado (esquema por defecto), en mayúsculas.
    pub user: String,
    pub schemas: &'a [String],
    /// esquema -> [(objeto, tipo)]
    pub objects: &'a HashMap<String, Vec<(String, String)>>,
    /// clave normalizada ("TABLA" o "ESQUEMA.TABLA") -> columnas
    pub cols: &'a HashMap<String, Vec<ColDesc>>,
}

#[derive(Debug, PartialEq)]
pub enum Need {
    Cols(String),
    Objects(String),
}

#[derive(Debug)]
pub struct Ctx {
    pub prefix: String,
    pub qualifier: Option<String>,
    /// Posición (en caracteres) donde empieza la palabra que se sustituye.
    pub start_char: usize,
    pub table_ctx: bool,
    pub refs: Vec<(String, Option<String>)>,
}

fn is_id(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || c == '#'
}

/// Normaliza un nombre de tabla tal como se escribió: sin comillas y en
/// mayúsculas salvo las partes entre comillas.
pub fn norm_key(name: &str) -> String {
    name.split('.')
        .map(|p| {
            if p.starts_with('"') && p.ends_with('"') && p.len() >= 2 {
                p[1..p.len() - 1].to_string()
            } else {
                p.to_uppercase()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

const STOP: [&str; 38] = [
    "WHERE", "GROUP", "ORDER", "HAVING", "ON", "USING", "SET", "VALUES", "CONNECT", "START",
    "UNION", "MINUS", "INTERSECT", "SELECT", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "FULL",
    "CROSS", "NATURAL", "WITH", "FOR", "FETCH", "OFFSET", "PARTITION", "SAMPLE", "RETURNING",
    "WHEN", "MERGE", "AS", "FROM", "INTO", "UPDATE", "DELETE", "PIVOT", "MODEL",
];

fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '-' && cs.get(i + 1) == Some(&'-') {
            while i < cs.len() && cs[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && cs.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < cs.len() && !(cs[i] == '*' && cs[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if c == '\'' {
            i += 1;
            while i < cs.len() && cs[i] != '\'' {
                i += 1;
            }
            i += 1;
        } else if is_id(c) || c == '"' {
            let st = i;
            while i < cs.len() && (is_id(cs[i]) || cs[i] == '.' || cs[i] == '"') {
                if cs[i] == '"' {
                    i += 1;
                    while i < cs.len() && cs[i] != '"' {
                        i += 1;
                    }
                }
                i += 1;
            }
            out.push(cs[st..i.min(cs.len())].iter().collect());
        } else {
            if c == ',' || c == '(' || c == ')' {
                out.push(c.to_string());
            }
            i += 1;
        }
    }
    out
}

/// Tablas (con alias) de la sentencia: FROM, JOIN, UPDATE, INTO, MERGE USING.
pub fn table_refs(stmt: &str) -> Vec<(String, Option<String>)> {
    let t = tokenize(stmt);
    let up: Vec<String> = t.iter().map(|x| x.to_uppercase()).collect();
    let kw: HashSet<&str> = highlight::KEYWORDS.split_whitespace().collect();
    let mut out = Vec::new();
    // FROM activo (con su nivel de paréntesis): una coma a ese nivel introduce otra tabla
    let mut from_depth: Option<i32> = None;
    let mut depth = 0i32;
    const END_FROM: [&str; 18] = [
        "WHERE", "GROUP", "ORDER", "HAVING", "CONNECT", "START", "UNION", "MINUS", "INTERSECT",
        "SELECT", "SET", "VALUES", "FETCH", "OFFSET", "RETURNING", "WHEN", "PIVOT", "MODEL",
    ];
    let mut i = 0;
    while i < t.len() {
        let u = up[i].as_str();
        let expect = match u {
            "(" => {
                depth += 1;
                false
            }
            ")" => {
                if from_depth == Some(depth) {
                    from_depth = None;
                }
                depth -= 1;
                false
            }
            "FROM" => {
                from_depth = Some(depth);
                true
            }
            "JOIN" | "UPDATE" | "INTO" | "USING" | "TABLE" => true,
            "," => from_depth == Some(depth),
            _ => {
                if END_FROM.contains(&u) && from_depth == Some(depth) {
                    from_depth = None;
                }
                false
            }
        };
        i += 1;
        if !expect || i >= t.len() || t[i] == "(" || t[i] == "," || t[i] == ")" {
            continue;
        }
        if STOP.contains(&up[i].as_str()) {
            continue;
        }
        let table = t[i].clone();
        i += 1;
        let mut alias = None;
        if i < t.len() && up[i] == "AS" {
            i += 1;
        }
        if i < t.len() {
            let a = up[i].as_str();
            let looks_id = t[i].chars().next().map_or(false, |c| is_id(c) || c == '"');
            if looks_id && !STOP.contains(&a) && !kw.contains(a) && !t[i].contains('.') {
                alias = Some(t[i].clone());
                i += 1;
            }
        }
        out.push((table, alias));
    }
    out
}

/// Analiza la posición del cursor. Devuelve None dentro de comentarios o cadenas.
pub fn context(text: &str, cursor_char: usize) -> Option<Ctx> {
    let b = crate::editor::char_to_byte(text, cursor_char);
    let before = &text[..b];
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    if line.contains("--") || line.matches('\'').count() % 2 == 1 {
        return None;
    }
    let ws = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_id(*c))
        .last()
        .map_or(b, |(i, _)| i);
    let prefix = before[ws..].to_string();
    let mut qualifier = None;
    let mut kw_end = ws;
    if before[..ws].ends_with('.') {
        let q_end = ws - 1;
        let qb = &before[..q_end];
        if qb.ends_with('"') {
            if let Some(s) = qb[..qb.len() - 1].rfind('"') {
                qualifier = Some(qb[s + 1..qb.len() - 1].to_string());
                kw_end = s;
            }
        } else {
            let s = qb
                .char_indices()
                .rev()
                .take_while(|(_, c)| is_id(*c))
                .last()
                .map_or(q_end, |(i, _)| i);
            if s < q_end {
                qualifier = Some(qb[s..].to_uppercase());
                kw_end = s;
            }
        }
    }
    let stmt = sqlsplit::at_cursor(text, b);
    let (stmt_text, stmt_start) = match &stmt {
        Some(s) if s.start <= b => (s.text.clone(), s.start),
        _ => (String::new(), b),
    };
    // Última palabra clave antes de la palabra actual: ¿esperamos una tabla?
    let head = if stmt_start <= kw_end { &text[stmt_start..kw_end] } else { "" };
    let toks = tokenize(head);
    let mut table_ctx = false;
    for tk in toks.iter().rev() {
        let u = tk.to_uppercase();
        match u.as_str() {
            "FROM" | "JOIN" | "UPDATE" | "INTO" | "TABLE" | "DESC" | "DESCRIBE" => {
                table_ctx = true;
                break;
            }
            "," => continue,
            _ if STOP.contains(&u.as_str()) || u == "AND" || u == "OR" || u == "BY" => break,
            _ => {}
        }
    }
    // "FROM tabla |" (ya hay tabla y estamos escribiendo el alias): no es contexto de tabla
    if table_ctx {
        let last = toks.last().map(|s| s.to_uppercase()).unwrap_or_default();
        if !matches!(last.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO" | "TABLE" | "DESC" | "DESCRIBE" | ",") {
            table_ctx = false;
        }
    }
    Some(Ctx {
        prefix,
        qualifier,
        start_char: text[..ws].chars().count(),
        table_ctx,
        refs: table_refs(&stmt_text),
    })
}

fn insert_text(name: &str, lower: bool) -> String {
    let plain = name
        .chars()
        .next()
        .map_or(false, |c| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || "_$#".contains(c));
    if !plain {
        format!("\"{name}\"")
    } else if lower {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

fn last_part(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

pub fn candidates(ctx: &Ctx, meta: &Meta, need: &mut Vec<Need>) -> Vec<Item> {
    let p = ctx.prefix.to_uppercase();
    let lower = !ctx.prefix.is_empty() && !ctx.prefix.chars().any(|c| c.is_uppercase());
    let mut items: Vec<Item> = Vec::new();

    let add_cols = |key: String, items: &mut Vec<Item>, need: &mut Vec<Need>| match meta.cols.get(&key) {
        Some(cs) => {
            for c in cs {
                items.push(Item {
                    label: c.name.clone(),
                    insert: insert_text(&c.name, lower),
                    detail: format!("{} · {}", c.data_type, last_part(&key)),
                    kind: Kind::Column,
                });
            }
        }
        None => {
            if !need.contains(&Need::Cols(key.clone())) {
                need.push(Need::Cols(key));
            }
        }
    };
    let add_objects = |owner: &str, items: &mut Vec<Item>, need: &mut Vec<Need>| match meta.objects.get(owner) {
        Some(objs) => {
            for (n, t) in objs {
                if matches!(t.as_str(), "TABLE" | "VIEW" | "SYNONYM" | "MATERIALIZED VIEW") {
                    items.push(Item {
                        label: n.clone(),
                        insert: insert_text(n, lower),
                        detail: t.to_lowercase(),
                        kind: Kind::Table,
                    });
                }
            }
        }
        None => {
            if !owner.is_empty() {
                need.push(Need::Objects(owner.to_string()));
            }
        }
    };

    if let Some(q) = &ctx.qualifier {
        let qu = q.to_uppercase();
        let by_ref = ctx.refs.iter().find(|(t, a)| {
            a.as_ref().map_or(false, |a| norm_key(a) == *q || a.to_uppercase() == qu)
                || norm_key(last_part(t)) == *q
                || norm_key(t) == *q
        });
        if let Some((t, _)) = by_ref {
            add_cols(norm_key(t), &mut items, need);
        } else if meta.schemas.iter().any(|s| s == q) {
            add_objects(q, &mut items, need);
        } else {
            add_cols(q.clone(), &mut items, need);
        }
    } else if ctx.table_ctx {
        add_objects(&meta.user, &mut items, need);
        for s in meta.schemas {
            items.push(Item { label: s.clone(), insert: insert_text(s, lower), detail: "esquema".into(), kind: Kind::Schema });
        }
    } else {
        let mut seen = HashSet::new();
        for (t, a) in &ctx.refs {
            let key = norm_key(t);
            if seen.insert(key.clone()) {
                add_cols(key, &mut items, need);
            }
            let alias = a.clone().unwrap_or_else(|| last_part(t).to_string());
            items.push(Item { label: alias.clone(), insert: alias, detail: format!("alias de {t}"), kind: Kind::Alias });
        }
        if !p.is_empty() {
            for k in highlight::KEYWORDS.split_whitespace().chain(highlight::FUNCTIONS.split_whitespace()) {
                items.push(Item {
                    label: k.to_string(),
                    insert: if lower { k.to_lowercase() } else { k.to_string() },
                    detail: String::new(),
                    kind: Kind::Keyword,
                });
            }
        }
    }

    // Filtrar: primero los que empiezan por el prefijo, luego los que lo contienen.
    let rank = |k: Kind| match k {
        Kind::Column => 0,
        Kind::Alias => 1,
        Kind::Table => 2,
        Kind::Schema => 3,
        Kind::Keyword => 4,
    };
    let mut seen = HashSet::new();
    let mut scored: Vec<(u8, u8, usize, Item)> = items
        .into_iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let u = it.label.to_uppercase();
            let m = if p.is_empty() || u.starts_with(&p) {
                0
            } else if u.contains(&p) {
                1
            } else {
                return None;
            };
            // No proponer exactamente lo que ya está escrito (salvo columnas)
            if !p.is_empty() && u == p && it.kind != Kind::Column {
                return None;
            }
            if !seen.insert((u, rank(it.kind))) {
                return None;
            }
            Some((m, rank(it.kind), i, it))
        })
        .collect();
    scored.sort_by_key(|(m, r, i, _)| (*m, *r, *i));
    scored.into_iter().take(300).map(|(_, _, _, it)| it).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta<'a>(
        schemas: &'a [String],
        objects: &'a HashMap<String, Vec<(String, String)>>,
        cols: &'a HashMap<String, Vec<ColDesc>>,
    ) -> Meta<'a> {
        Meta { user: "HR".into(), schemas, objects, cols }
    }

    fn col(n: &str) -> ColDesc {
        ColDesc { name: n.into(), data_type: "NUMBER".into(), nullable: true }
    }

    #[test]
    fn refs() {
        let r = table_refs("select e.x from hr.emp e join dept d on d.id = e.dept_id, locs l where 1=1");
        assert_eq!(
            r,
            vec![
                ("hr.emp".to_string(), Some("e".to_string())),
                ("dept".to_string(), Some("d".to_string())),
                ("locs".to_string(), Some("l".to_string())),
            ]
        );
        let r = table_refs("select * from a join b on nvl(a.x, 0) = b.y where c in (select 1 from z)");
        assert_eq!(
            r.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "z"]
        );
        let r = table_refs("update emp set a = 1 where b = 2");
        assert_eq!(r, vec![("emp".to_string(), None)]);
    }

    #[test]
    fn alias_columns() {
        let text = "select e. from emp e";
        let ctx = context(text, 9).unwrap();
        assert_eq!(ctx.qualifier.as_deref(), Some("E"));
        let schemas = vec!["HR".to_string()];
        let objects = HashMap::new();
        let mut cols = HashMap::new();
        cols.insert("EMP".to_string(), vec![col("EMPNO"), col("ENAME")]);
        let m = meta(&schemas, &objects, &cols);
        let mut need = vec![];
        let c = candidates(&ctx, &m, &mut need);
        assert_eq!(c.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), vec!["EMPNO", "ENAME"]);
        assert!(need.is_empty());
    }

    #[test]
    fn prefix_columns_and_need() {
        let text = "select ena\nfrom emp, dept";
        let ctx = context(text, 10).unwrap();
        assert_eq!(ctx.prefix, "ena");
        assert!(!ctx.table_ctx);
        let schemas = vec![];
        let objects = HashMap::new();
        let mut cols = HashMap::new();
        cols.insert("EMP".to_string(), vec![col("EMPNO"), col("ENAME")]);
        let m = meta(&schemas, &objects, &cols);
        let mut need = vec![];
        let c = candidates(&ctx, &m, &mut need);
        assert_eq!(c[0].label, "ENAME");
        assert_eq!(c[0].insert, "ename");
        assert_eq!(need, vec![Need::Cols("DEPT".into())]);
    }

    #[test]
    fn table_context() {
        let text = "select * from em";
        let ctx = context(text, text.len()).unwrap();
        assert!(ctx.table_ctx);
        let schemas = vec![];
        let mut objects = HashMap::new();
        objects.insert("HR".to_string(), vec![("EMP".to_string(), "TABLE".to_string()), ("DEPT".to_string(), "TABLE".to_string())]);
        let cols = HashMap::new();
        let m = meta(&schemas, &objects, &cols);
        let c = candidates(&ctx, &m, &mut vec![]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].label, "EMP");
        // escribiendo el alias ya no se proponen tablas
        let ctx = context("select * from emp e", 19).unwrap();
        assert!(!ctx.table_ctx);
    }

    #[test]
    fn no_completion_in_string() {
        assert!(context("select 'abc", 11).is_none());
        assert!(context("-- comentario ab", 16).is_none());
    }
}
