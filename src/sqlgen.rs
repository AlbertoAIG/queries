//! Genera sentencias INSERT / UPDATE / DELETE a partir de filas de un resultado.

use crate::db::ColMeta;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Insert,
    Update,
    Delete,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Insert => "INSERT",
            Kind::Update => "UPDATE",
            Kind::Delete => "DELETE",
        }
    }
}

/// Nombre de columna/tabla tal cual si es un identificador normal, si no entre comillas.
pub fn ident(name: &str) -> String {
    let plain = name.chars().next().map_or(false, |c| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || "_$#".contains(c));
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn is_lob_text(c: &ColMeta) -> bool {
    let t = c.type_name.to_uppercase();
    t.starts_with("CLOB") || t.starts_with("NCLOB") || t.starts_with("LONG")
}

/// Literal Oracle para un valor (tal como lo muestra la tabla).
pub fn literal(v: Option<&str>, c: &ColMeta) -> String {
    let Some(v) = v else { return "NULL".into() };
    let t = c.type_name.to_uppercase();
    if c.binary {
        return "NULL /* binario no exportable */".into();
    }
    if t.starts_with("DATE") {
        return format!("TO_DATE({}, 'YYYY-MM-DD HH24:MI:SS')", quote(v));
    }
    if t.starts_with("TIMESTAMP") {
        if t.contains("LOCAL") || !t.contains("TIME ZONE") {
            return format!("TO_TIMESTAMP({}, 'YYYY-MM-DD HH24:MI:SS.FF')", quote(v));
        }
        return format!("TO_TIMESTAMP_TZ({}, 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM')", quote(v));
    }
    if c.numeric && v.parse::<f64>().is_ok() {
        return v.to_string();
    }
    if t.starts_with("RAW") && v.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return format!("HEXTORAW({})", quote(v));
    }
    if is_lob_text(c) && v.chars().count() > 3000 {
        // los literales de cadena de Oracle admiten como máximo 4000 bytes
        let chars: Vec<char> = v.chars().collect();
        let parts: Vec<String> = chars
            .chunks(1000)
            .map(|ch| format!("TO_CLOB({})", quote(&ch.iter().collect::<String>())))
            .collect();
        return parts.join(" || ");
    }
    quote(v)
}

fn cond(col: &ColMeta, v: Option<&str>) -> String {
    match v {
        None => format!("{} IS NULL", ident(&col.name)),
        Some(_) => format!("{} = {}", ident(&col.name), literal(v, col)),
    }
}

/// `keys`: columnas del WHERE para UPDATE/DELETE. Si está vacío se usan todas
/// las columnas comparables (no LOB ni binarias).
pub fn generate(kind: Kind, table: &str, cols: &[ColMeta], rows: &[Vec<Option<String>>], keys: &[usize]) -> String {
    let table = table
        .split('.')
        .map(|p| if p.starts_with('"') { p.to_string() } else { ident(&p.to_uppercase()) })
        .collect::<Vec<_>>()
        .join(".");
    let where_cols: Vec<usize> = if keys.is_empty() {
        (0..cols.len()).filter(|&i| !cols[i].binary && !is_lob_text(&cols[i])).collect()
    } else {
        keys.to_vec()
    };
    let mut out = String::new();
    for r in rows {
        let val = |i: usize| r.get(i).and_then(|v| v.as_deref());
        let stmt = match kind {
            Kind::Insert => {
                let idx: Vec<usize> = (0..cols.len()).filter(|&i| !cols[i].binary).collect();
                format!(
                    "INSERT INTO {table} ({}) VALUES ({});",
                    idx.iter().map(|&i| ident(&cols[i].name)).collect::<Vec<_>>().join(", "),
                    idx.iter().map(|&i| literal(val(i), &cols[i])).collect::<Vec<_>>().join(", ")
                )
            }
            Kind::Update => {
                let set: Vec<String> = (0..cols.len())
                    .filter(|i| !where_cols.contains(i) && !cols[*i].binary)
                    .map(|i| format!("{} = {}", ident(&cols[i].name), literal(val(i), &cols[i])))
                    .collect();
                if set.is_empty() {
                    "-- UPDATE: todas las columnas son clave, no hay nada que actualizar".to_string()
                } else {
                    format!(
                        "UPDATE {table} SET {} WHERE {};",
                        set.join(", "),
                        where_cols.iter().map(|&i| cond(&cols[i], val(i))).collect::<Vec<_>>().join(" AND ")
                    )
                }
            }
            Kind::Delete => format!(
                "DELETE FROM {table} WHERE {};",
                where_cols.iter().map(|&i| cond(&cols[i], val(i))).collect::<Vec<_>>().join(" AND ")
            ),
        };
        out.push_str(&stmt);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(n: &str, t: &str, numeric: bool) -> ColMeta {
        ColMeta { name: n.into(), type_name: t.into(), numeric, binary: false }
    }

    #[test]
    fn statements() {
        let cols = vec![col("ID", "NUMBER(10)", true), col("NOMBRE", "VARCHAR2(30)", false), col("ALTA", "DATE", false)];
        let rows = vec![vec![Some("7".into()), Some("O'Brien".into()), None]];
        assert_eq!(
            generate(Kind::Insert, "hr.emp", &cols, &rows, &[]),
            "INSERT INTO HR.EMP (ID, NOMBRE, ALTA) VALUES (7, 'O''Brien', NULL);\n"
        );
        assert_eq!(
            generate(Kind::Update, "emp", &cols, &rows, &[0]),
            "UPDATE EMP SET NOMBRE = 'O''Brien', ALTA = NULL WHERE ID = 7;\n"
        );
        assert_eq!(
            generate(Kind::Delete, "emp", &cols, &rows, &[]),
            "DELETE FROM EMP WHERE ID = 7 AND NOMBRE = 'O''Brien' AND ALTA IS NULL;\n"
        );
        let d = vec![vec![Some("1".into()), Some("x".into()), Some("2024-01-31 10:00:00".into())]];
        assert!(generate(Kind::Insert, "t", &cols, &d, &[]).contains("TO_DATE('2024-01-31 10:00:00', 'YYYY-MM-DD HH24:MI:SS')"));
        assert_eq!(ident("Mixto"), "\"Mixto\"");
    }
}
