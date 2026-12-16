//! Separación de scripts en sentencias (estilo SQL*Plus / DBeaver) y
//! detección de consultas editables (SELECT simple sobre una tabla).

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Stmt {
    pub text: String,
    /// Posiciones en bytes dentro del texto original.
    pub start: usize,
    pub end: usize,
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'#'
}

fn is_plsql_start(head: &str) -> bool {
    let h = head
        .split_whitespace()
        .take(6)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    let word = |s: &str, w: &str| {
        s.starts_with(w)
            && s[w.len()..]
                .bytes()
                .next()
                .map_or(true, |c| !is_ident(c))
    };
    if word(&h, "DECLARE") || word(&h, "BEGIN") {
        return true;
    }
    if !word(&h, "CREATE") {
        return false;
    }
    let mut rest = h["CREATE".len()..].trim_start();
    if let Some(r) = rest.strip_prefix("OR REPLACE") {
        rest = r.trim_start();
    }
    for p in ["EDITIONABLE", "NONEDITIONABLE"] {
        if let Some(r) = rest.strip_prefix(p) {
            rest = r.trim_start();
        }
    }
    ["PROCEDURE", "FUNCTION", "PACKAGE", "TRIGGER", "TYPE", "LIBRARY", "JAVA"]
        .iter()
        .any(|k| word(rest, k))
}

/// ¿La línea que contiene `i` es sólo una barra "/"?
fn line_is_slash(b: &[u8], i: usize) -> bool {
    let mut s = i;
    while s > 0 && b[s - 1] != b'\n' {
        s -= 1;
    }
    let mut e = i;
    while e < b.len() && b[e] != b'\n' {
        e += 1;
    }
    b[s..e]
        .iter()
        .filter(|c| !c.is_ascii_whitespace())
        .eq([b'/'].iter())
}

/// Divide un script. Con `blank_lines`, una línea en blanco también separa
/// sentencias (como el modo "sentencia bajo el cursor" de DBeaver).
pub fn split(src: &str, blank_lines: bool) -> Vec<Stmt> {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut i = 0;
    let mut start: Option<usize> = None;
    let mut plsql = false;

    let push = |out: &mut Vec<Stmt>, s: usize, e: usize| {
        let t = src[s..e].trim();
        if !t.is_empty() {
            out.push(Stmt {
                text: t.to_string(),
                start: s,
                end: e,
            });
        }
    };

    while i < n {
        let c = b[i];
        if c == b'-' && i + 1 < n && b[i + 1] == b'-' {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        if c == b'/' && line_is_slash(b, i) {
            if let Some(s) = start {
                push(&mut out, s, i);
            }
            start = None;
            plsql = false;
            i += 1;
            continue;
        }
        // q'[...]' (comillas alternativas de Oracle)
        if (c == b'q' || c == b'Q')
            && i + 2 < n
            && b[i + 1] == b'\''
            && (i == 0 || !is_ident(b[i - 1]) || b[i - 1] == b'n' || b[i - 1] == b'N')
        {
            if start.is_none() {
                start = Some(i);
            }
            let d = b[i + 2];
            let close = match d {
                b'[' => b']',
                b'(' => b')',
                b'{' => b'}',
                b'<' => b'>',
                x => x,
            };
            i += 3;
            while i + 1 < n && !(b[i] == close && b[i + 1] == b'\'') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        if c == b'\'' {
            if start.is_none() {
                start = Some(i);
            }
            i += 1;
            while i < n {
                if b[i] == b'\'' {
                    if i + 1 < n && b[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(n);
            continue;
        }
        if c == b'"' {
            if start.is_none() {
                start = Some(i);
            }
            i += 1;
            while i < n && b[i] != b'"' {
                i += 1;
            }
            i = (i + 1).min(n);
            continue;
        }
        if c == b';' && !plsql {
            if let Some(s) = start {
                push(&mut out, s, i);
            }
            start = None;
            i += 1;
            continue;
        }
        if c == b'\n' && blank_lines && !plsql && start.is_some() {
            let mut j = i + 1;
            while j < n && (b[j] == b' ' || b[j] == b'\t' || b[j] == b'\r') {
                j += 1;
            }
            if j >= n || b[j] == b'\n' {
                push(&mut out, start.unwrap(), i);
                start = None;
                i = j;
                continue;
            }
        }
        if !c.is_ascii_whitespace() && start.is_none() {
            start = Some(i);
            plsql = is_plsql_start(&src[i..]);
        }
        i += 1;
    }
    if let Some(s) = start {
        push(&mut out, s, n);
    }
    out
}

/// Sentencia bajo el cursor (posición en bytes).
pub fn at_cursor(src: &str, byte: usize) -> Option<Stmt> {
    let mut best: Option<Stmt> = None;
    for s in split(src, true) {
        if s.start <= byte {
            best = Some(s);
        } else {
            if best.is_none() {
                best = Some(s);
            }
            break;
        }
    }
    best
}

#[derive(Debug)]
pub struct Editable {
    pub table: String,
    pub rewritten: String,
}

/// Tokens de primer nivel (fuera de paréntesis, comillas y comentarios).
fn top_tokens(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut i = 0;
    while i < n {
        let c = b[i];
        if c == b'-' && i + 1 < n && b[i + 1] == b'-' {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        match c {
            b'\'' => {
                i += 1;
                while i < n && b[i] != b'\'' {
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                let st = i;
                i += 1;
                while i < n && b[i] != b'"' {
                    i += 1;
                }
                i += 1;
                // identificador citado, posiblemente con esquema: "A"."B"
                while i < n && (b[i] == b'.' || is_ident(b[i]) || b[i] == b'"') {
                    if b[i] == b'"' {
                        i += 1;
                        while i < n && b[i] != b'"' {
                            i += 1;
                        }
                    }
                    i += 1;
                }
                if depth == 0 {
                    out.push((st, i.min(n)));
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
            }
            b',' | b'*' | b'@' => {
                if depth == 0 {
                    out.push((i, i + 1));
                }
                i += 1;
            }
            c if is_ident(c) => {
                let st = i;
                while i < n && (is_ident(b[i]) || b[i] == b'.' || b[i] == b'"') {
                    if b[i] == b'"' {
                        i += 1;
                        while i < n && b[i] != b'"' {
                            i += 1;
                        }
                    }
                    i += 1;
                }
                if depth == 0 {
                    out.push((st, i.min(n)));
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Si la consulta es un SELECT simple de una sola tabla, devuelve la tabla y
/// la consulta reescrita para obtener el ROWID (necesario para editar).
pub fn editable_target(sql: &str) -> Option<Editable> {
    let s = sql.trim().trim_end_matches(';').trim();
    let up = s.to_ascii_uppercase();
    let toks = top_tokens(&up);
    let tok = |k: usize| &up[toks[k].0..toks[k].1];
    if toks.is_empty() || tok(0) != "SELECT" {
        return None;
    }
    const FORBIDDEN: [&str; 14] = [
        "DISTINCT", "UNIQUE", "UNION", "INTERSECT", "MINUS", "GROUP", "JOIN", "CONNECT",
        "PIVOT", "UNPIVOT", "MODEL", "HAVING", "@", "MATCH_RECOGNIZE",
    ];
    if toks.iter().any(|&(a, b)| FORBIDDEN.contains(&&up[a..b])) {
        return None;
    }
    let f = (1..toks.len()).find(|&k| tok(k) == "FROM")?;
    if f + 1 >= toks.len() {
        return None;
    }
    // La tabla debe ir justo detrás del FROM (no una subconsulta)
    let between = &up[toks[f].1..toks[f + 1].0];
    if !between.trim().is_empty() {
        return None;
    }
    let table_span = toks[f + 1];
    let table = s[table_span.0..table_span.1].to_string();
    if table.starts_with(|c: char| c.is_ascii_digit()) || table == "," {
        return None;
    }
    const CLAUSES: [&str; 9] = [
        "WHERE", "ORDER", "FOR", "FETCH", "OFFSET", "START", "SAMPLE", "PARTITION", "AS",
    ];
    let mut alias = None;
    let mut k = f + 2;
    if k < toks.len() && !CLAUSES.contains(&tok(k)) && tok(k) != "," {
        alias = Some(s[toks[k].0..toks[k].1].to_string());
        k += 1;
    }
    // Una coma antes del WHERE = varias tablas
    while k < toks.len() && tok(k) != "WHERE" {
        if tok(k) == "," {
            return None;
        }
        k += 1;
    }
    let q = alias.unwrap_or_else(|| table.clone());
    let list = s[toks[0].1..toks[f].0].trim();
    let list = if list == "*" {
        format!("{q}.*")
    } else {
        list.to_string()
    };
    let rest = &s[toks[f].0..];
    Some(Editable {
        table,
        rewritten: format!("SELECT ROWIDTOCHAR({q}.ROWID) AS \"__RID__\", {list} {rest}"),
    })
}

/// Nombre del objeto en un CREATE PROCEDURE/FUNCTION/PACKAGE/TRIGGER/TYPE.
pub fn plsql_object_name(sql: &str) -> Option<String> {
    let up = sql.to_ascii_uppercase();
    let toks = top_tokens(&up);
    let mut k = toks
        .iter()
        .position(|&(a, b)| {
            matches!(&up[a..b], "PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER" | "TYPE")
        })?
        + 1;
    if k < toks.len() && &up[toks[k].0..toks[k].1] == "BODY" {
        k += 1;
    }
    let (a, b) = *toks.get(k)?;
    let name = &up[a..b];
    Some(name.rsplit('.').next()?.trim_matches('"').to_string())
}

pub fn is_select_like(sql: &str) -> bool {
    let up = sql.trim_start().get(..6).unwrap_or("").to_ascii_uppercase();
    up.starts_with("SELECT") || up.starts_with("WITH")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_script() {
        let s = "select 1 from dual;\n-- c;\nupdate t set a='x;y';\n\nbegin\n  null;\nend;\n/\nselect 2 from dual";
        let v = split(s, false);
        assert_eq!(v.len(), 4, "{v:?}");
        assert_eq!(v[0].text, "select 1 from dual");
        assert_eq!(v[1].text, "update t set a='x;y'");
        assert_eq!(v[2].text, "begin\n  null;\nend;");
        assert_eq!(v[3].text, "select 2 from dual");
    }

    #[test]
    fn blank_lines() {
        let s = "select 1 from dual\n\nselect 2 from dual";
        assert_eq!(split(s, true).len(), 2);
        assert_eq!(split(s, false).len(), 1);
        let c = at_cursor(s, s.len() - 2).unwrap();
        assert_eq!(c.text, "select 2 from dual");
    }

    #[test]
    fn editable() {
        let e = editable_target("SELECT * FROM emp WHERE x = 1").unwrap();
        assert_eq!(e.table, "emp");
        assert_eq!(
            e.rewritten,
            "SELECT ROWIDTOCHAR(emp.ROWID) AS \"__RID__\", emp.* FROM emp WHERE x = 1"
        );
        let e = editable_target("select e.a, e.b from hr.emp e order by 1").unwrap();
        assert_eq!(e.table, "hr.emp");
        assert!(e.rewritten.starts_with("SELECT ROWIDTOCHAR(e.ROWID)"));
        assert!(editable_target("select * from a, b").is_none());
        assert!(editable_target("select * from a join b on a.x=b.x").is_none());
        assert!(editable_target("select count(*) from a group by x").is_none());
        assert!(editable_target("select * from (select 1 from dual)").is_none());
        assert!(editable_target("select x from a where y in (select y from b, c)").is_some());
    }

    #[test]
    fn plsql_name() {
        assert_eq!(
            plsql_object_name("create or replace package body hr.pkg_x as").as_deref(),
            Some("PKG_X")
        );
    }
}
