//! Resaltado de sintaxis SQL/PLSQL muy ligero (un único recorrido).

use eframe::egui::{text::LayoutJob, Color32, FontId, TextFormat};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

pub const KEYWORDS: &str = "SELECT FROM WHERE AND OR NOT IN IS NULL LIKE BETWEEN EXISTS JOIN INNER LEFT RIGHT FULL OUTER CROSS ON AS GROUP BY ORDER HAVING UNION ALL INTERSECT MINUS DISTINCT INSERT INTO VALUES UPDATE SET DELETE MERGE USING MATCHED WHEN THEN ELSE END CASE CREATE REPLACE ALTER DROP TABLE VIEW INDEX SEQUENCE SYNONYM PACKAGE BODY PROCEDURE FUNCTION TRIGGER TYPE BEGIN DECLARE EXCEPTION RETURN RETURNING IF ELSIF LOOP FOR WHILE EXIT CONTINUE CURSOR OPEN FETCH CLOSE COMMIT ROLLBACK SAVEPOINT GRANT REVOKE WITH ASC DESC NULLS FIRST LAST ROWNUM ROWID SYSDATE SYSTIMESTAMP DUAL PRIMARY KEY FOREIGN REFERENCES CONSTRAINT UNIQUE CHECK DEFAULT VARCHAR2 NVARCHAR2 CHAR NCHAR NUMBER DATE TIMESTAMP CLOB BLOB NCLOB RAW LONG INTEGER BOOLEAN PLS_INTEGER BINARY_INTEGER TRUNCATE COMMENT PARTITION OVER ROWS ONLY OFFSET NEXT PRIOR CONNECT START LEVEL IMMEDIATE EXECUTE PRAGMA RAISE OTHERS OUT NOCOPY CONSTANT FORALL BULK COLLECT LIMIT RECORD ROWTYPE TRUE FALSE GLOBAL TEMPORARY PRESERVE PURGE CASCADE MATERIALIZED REFRESH TABLESPACE NOLOGGING ENABLE DISABLE AUTHID CURRENT_USER DEFINER IS AS OF ANY SOME";

pub const FUNCTIONS: &str = "NVL NVL2 DECODE TO_CHAR TO_DATE TO_NUMBER TO_TIMESTAMP COUNT SUM MAX MIN AVG SUBSTR INSTR TRIM LTRIM RTRIM UPPER LOWER INITCAP COALESCE ROUND TRUNC LENGTH LPAD RPAD ADD_MONTHS MONTHS_BETWEEN LAST_DAY LISTAGG ROW_NUMBER RANK DENSE_RANK LAG LEAD CAST EXTRACT REGEXP_LIKE REGEXP_SUBSTR REGEXP_REPLACE REGEXP_INSTR REGEXP_COUNT SYS_GUID ABS MOD CEIL FLOOR POWER SQRT GREATEST LEAST NULLIF CONCAT CHR ASCII USER UID SYS_CONTEXT DBMS_OUTPUT PUT_LINE NTILE FIRST_VALUE LAST_VALUE XMLAGG JSON_VALUE JSON_TABLE JSON_OBJECT";

fn sets() -> &'static (HashSet<&'static str>, HashSet<&'static str>) {
    static S: OnceLock<(HashSet<&'static str>, HashSet<&'static str>)> = OnceLock::new();
    S.get_or_init(|| {
        (
            KEYWORDS.split_whitespace().collect(),
            FUNCTIONS.split_whitespace().collect(),
        )
    })
}

#[derive(Clone, Copy)]
enum Kind {
    Plain,
    Keyword,
    Func,
    Str,
    Num,
    Comment,
    Quoted,
    Table,
    Op,
    Bind,
}

/// Colores del editor (configurables en Ajustes).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[serde(default)]
pub struct SyntaxColors {
    pub text: [u8; 3],
    pub keyword: [u8; 3],
    pub function: [u8; 3],
    pub table: [u8; 3],
    pub string: [u8; 3],
    pub number: [u8; 3],
    pub comment: [u8; 3],
    pub quoted: [u8; 3],
    pub operator: [u8; 3],
    pub bind: [u8; 3],
    pub background: [u8; 3],
    pub line_numbers: [u8; 3],
}

impl Default for SyntaxColors {
    fn default() -> Self {
        Self::dark()
    }
}

impl SyntaxColors {
    pub fn dark() -> Self {
        SyntaxColors {
            text: [0xd4, 0xd4, 0xd4],
            keyword: [0x56, 0x9c, 0xd6],
            function: [0xdc, 0xdc, 0xaa],
            table: [0x4e, 0xc9, 0xb0],
            string: [0xce, 0x91, 0x78],
            number: [0xb5, 0xce, 0xa8],
            comment: [0x6a, 0x99, 0x55],
            quoted: [0x9c, 0xdc, 0xfe],
            operator: [0xd4, 0xd4, 0xd4],
            bind: [0xc5, 0x86, 0xc0],
            background: [0x18, 0x19, 0x1b],
            line_numbers: [0x5f, 0x5f, 0x5f],
        }
    }
    pub fn light() -> Self {
        SyntaxColors {
            text: [0x1e, 0x1e, 0x1e],
            keyword: [0x00, 0x33, 0xb3],
            function: [0x79, 0x5e, 0x26],
            table: [0x26, 0x7f, 0x99],
            string: [0xa3, 0x15, 0x15],
            number: [0x09, 0x86, 0x58],
            comment: [0x00, 0x80, 0x00],
            quoted: [0x00, 0x70, 0xc1],
            operator: [0x1e, 0x1e, 0x1e],
            bind: [0xaf, 0x00, 0xdb],
            background: [0xff, 0xff, 0xff],
            line_numbers: [0xa0, 0xa0, 0xa0],
        }
    }
    /// (etiqueta, color) para la pantalla de Ajustes.
    pub fn fields_mut(&mut self) -> [(&'static str, &mut [u8; 3]); 12] {
        [
            ("Texto / columnas", &mut self.text),
            ("Palabras clave (SELECT, FROM…)", &mut self.keyword),
            ("Funciones (NVL, TO_CHAR…)", &mut self.function),
            ("Tablas (tras FROM, JOIN, INTO, UPDATE)", &mut self.table),
            ("Cadenas / valores 'texto'", &mut self.string),
            ("Números", &mut self.number),
            ("Comentarios", &mut self.comment),
            ("Identificadores \"entre comillas\"", &mut self.quoted),
            ("Operadores y signos (= , ( ) ;)", &mut self.operator),
            ("Variables (:var, &var)", &mut self.bind),
            ("Fondo del editor", &mut self.background),
            ("Números de línea", &mut self.line_numbers),
        ]
    }
}

pub fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Palabras clave tras las que viene un nombre de tabla.
const TABLE_KW: [&str; 6] = ["FROM", "JOIN", "INTO", "UPDATE", "TABLE", "DESCRIBE"];
/// Palabras clave que cierran la lista de tablas del FROM.
const END_FROM: [&str; 16] = [
    "WHERE", "GROUP", "ORDER", "HAVING", "CONNECT", "START", "UNION", "MINUS", "INTERSECT", "SELECT",
    "SET", "VALUES", "ON", "USING", "FETCH", "RETURNING",
];

pub fn layout_job(text: &str, pal: &SyntaxColors, size: f32) -> LayoutJob {
    let font = FontId::monospace(size);
    let (kws, funcs) = sets();
    let mut job = LayoutJob::default();
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    let push = |job: &mut LayoutJob, s: usize, e: usize, k: Kind| {
        let color = c32(match k {
            Kind::Plain => pal.text,
            Kind::Keyword => pal.keyword,
            Kind::Func => pal.function,
            Kind::Str => pal.string,
            Kind::Num => pal.number,
            Kind::Comment => pal.comment,
            Kind::Quoted => pal.quoted,
            Kind::Table => pal.table,
            Kind::Op => pal.operator,
            Kind::Bind => pal.bind,
        });
        job.append(
            &text[s..e],
            0.0,
            TextFormat {
                font_id: font.clone(),
                color,
                italics: matches!(k, Kind::Comment),
                ..Default::default()
            },
        );
    };
    let mut plain_start = 0;
    // estado para reconocer nombres de tabla
    let mut expect_table = false;
    let mut in_from = false;
    let mut depth = 0i32;
    let mut from_depth = 0i32;
    while i < n {
        let c = b[i];
        let tok: Option<(usize, Kind)> = if c == b'-' && i + 1 < n && b[i + 1] == b'-' {
            let mut j = i;
            while j < n && b[j] != b'\n' {
                j += 1;
            }
            Some((j, Kind::Comment))
        } else if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            let mut j = i + 2;
            while j + 1 < n && !(b[j] == b'*' && b[j + 1] == b'/') {
                j += 1;
            }
            Some(((j + 2).min(n), Kind::Comment))
        } else if c == b'\'' {
            let mut j = i + 1;
            while j < n {
                if b[j] == b'\'' {
                    if j + 1 < n && b[j + 1] == b'\'' {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            expect_table = false;
            Some(((j + 1).min(n), Kind::Str))
        } else if c == b'"' {
            let mut j = i + 1;
            while j < n && b[j] != b'"' && b[j] != b'\n' {
                j += 1;
            }
            let end = (j + 1).min(n);
            if expect_table {
                expect_table = end < n && b[end] == b'.';
                Some((end, Kind::Table))
            } else {
                Some((end, Kind::Quoted))
            }
        } else if (c == b':' || c == b'&') && i + 1 < n && (b[i + 1].is_ascii_alphabetic() || b[i + 1] == b'&') {
            let mut j = i + 1;
            while j < n && (is_word(b[j]) || b[j] == b'&') {
                j += 1;
            }
            Some((j, Kind::Bind))
        } else if c.is_ascii_digit() && (i == 0 || !is_word(b[i - 1])) {
            let mut j = i;
            while j < n && (b[j].is_ascii_digit() || b[j] == b'.') {
                j += 1;
            }
            Some((j, Kind::Num))
        } else if c.is_ascii_alphabetic() && (i == 0 || !is_word(b[i - 1])) {
            let mut j = i;
            while j < n && is_word(b[j]) {
                j += 1;
            }
            let w = text[i..j].to_ascii_uppercase();
            if kws.contains(w.as_str()) {
                let w = w.as_str();
                if TABLE_KW.contains(&w) {
                    expect_table = true;
                    if w == "FROM" {
                        in_from = true;
                        from_depth = depth;
                    }
                } else {
                    expect_table = false;
                    if END_FROM.contains(&w) && depth <= from_depth {
                        in_from = false;
                    }
                }
                Some((j, Kind::Keyword))
            } else if funcs.contains(w.as_str()) {
                Some((j, Kind::Func))
            } else if expect_table {
                // ESQUEMA.TABLA: seguir esperando tras el punto
                expect_table = j < n && b[j] == b'.';
                Some((j, Kind::Table))
            } else {
                // palabra normal: avanzar sin cortar el tramo plano
                i = j;
                continue;
            }
        } else if b"=<>!+-*/|,;()%".contains(&c) {
            match c {
                b'(' => {
                    depth += 1;
                    expect_table = false;
                }
                b')' => {
                    if in_from && depth == from_depth {
                        in_from = false;
                    }
                    depth -= 1;
                }
                b',' => expect_table = in_from && depth == from_depth,
                _ => expect_table = false,
            }
            Some((i + 1, Kind::Op))
        } else if c == b'.' {
            // ESQUEMA.TABLA: el punto no corta la espera de tabla
            Some((i + 1, Kind::Op))
        } else {
            None
        };
        match tok {
            Some((end, kind)) => {
                if plain_start < i {
                    push(&mut job, plain_start, i, Kind::Plain);
                }
                push(&mut job, i, end, kind);
                i = end;
                plain_start = end;
            }
            None => {
                // avanzar un carácter completo (UTF-8)
                i += 1;
                while i < n && (b[i] & 0xC0) == 0x80 {
                    i += 1;
                }
            }
        }
    }
    if plain_start < n {
        push(&mut job, plain_start, n, Kind::Plain);
    }
    if job.sections.is_empty() {
        push(&mut job, 0, 0, Kind::Plain);
    }
    job
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'#' || c >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colored(text: &str, color: [u8; 3]) -> Vec<String> {
        let pal = SyntaxColors::dark();
        let job = layout_job(text, &pal, 14.0);
        job.sections
            .iter()
            .filter(|s| s.format.color == c32(color))
            .map(|s| text[s.byte_range.clone()].to_string())
            .collect()
    }

    #[test]
    fn tables_are_detected() {
        let p = SyntaxColors::dark();
        let t = colored("select a, b from hr.emp e, dept d join loc l on l.id = d.id where x in (select 1 from z)", p.table);
        assert_eq!(t, vec!["hr", "emp", "dept", "loc", "z"]);
        let t = colored("UPDATE emp SET a = :v WHERE b = 'año'", p.table);
        assert_eq!(t, vec!["emp"]);
        assert_eq!(colored("UPDATE emp SET a = :v", p.bind), vec![":v"]);
    }
}
