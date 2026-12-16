//! Lector de tnsnames.ora (con soporte de IFILE y comentarios #).

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct TnsEntry {
    pub alias: String,
    /// Descriptor completo "(DESCRIPTION=...)" en una sola línea; se usa como cadena de conexión.
    pub descriptor: String,
    pub host: String,
    pub service: String,
}

pub fn default_path() -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Ok(t) = std::env::var("TNS_ADMIN") {
        cands.push(PathBuf::from(t).join("tnsnames.ora"));
    }
    if let Ok(h) = std::env::var("ORACLE_HOME") {
        cands.push(PathBuf::from(h).join("network").join("admin").join("tnsnames.ora"));
    }
    cands.into_iter().find(|p| p.exists())
}

pub fn load(path: &Path) -> Result<Vec<TnsEntry>, String> {
    let mut out = Vec::new();
    load_into(path, &mut out, 0)?;
    out.sort_by(|a, b| a.alias.to_uppercase().cmp(&b.alias.to_uppercase()));
    out.dedup_by(|a, b| a.alias.eq_ignore_ascii_case(&b.alias));
    Ok(out)
}

fn load_into(path: &Path, out: &mut Vec<TnsEntry>, depth: usize) -> Result<(), String> {
    if depth > 5 {
        return Ok(());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (text, _, _) = encoding_rs::WINDOWS_1252.decode(&bytes);
    let clean: String = text
        .lines()
        .map(|l| match l.find('#') {
            Some(i) => &l[..i],
            None => l,
        })
        .collect::<Vec<_>>()
        .join("\n");

    let b = clean.as_bytes();
    let mut i = 0;
    while i < b.len() {
        // Nombre (alias) hasta '='
        let name_start = i;
        while i < b.len() && b[i] != b'=' && b[i] != b'(' {
            i += 1;
        }
        if i >= b.len() || b[i] == b'(' {
            // basura sin '=': saltar paréntesis balanceados
            i = skip_parens(b, i);
            continue;
        }
        let name = clean[name_start..i].trim().to_string();
        i += 1; // '='
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if name.eq_ignore_ascii_case("IFILE") {
            let st = i;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            let f = clean[st..i].trim().trim_matches('"').to_string();
            let p = PathBuf::from(&f);
            let p = if p.is_absolute() {
                p
            } else {
                path.parent().unwrap_or(Path::new(".")).join(p)
            };
            let _ = load_into(&p, out, depth + 1);
            continue;
        }
        if i >= b.len() || b[i] != b'(' {
            continue;
        }
        let st = i;
        i = skip_parens(b, i);
        let desc: String = clean[st..i].split_whitespace().collect::<Vec<_>>().join("");
        let host = extract(&desc, "HOST=");
        let service = {
            let s = extract(&desc, "SERVICE_NAME=");
            if s.is_empty() {
                extract(&desc, "SID=")
            } else {
                s
            }
        };
        for alias in name.split(',') {
            let alias = alias.trim();
            if !alias.is_empty() {
                out.push(TnsEntry {
                    alias: alias.to_string(),
                    descriptor: desc.clone(),
                    host: host.clone(),
                    service: service.clone(),
                });
            }
        }
    }
    Ok(())
}

fn skip_parens(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0i32;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth <= 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i
}

fn extract(desc: &str, key: &str) -> String {
    let up = desc.to_ascii_uppercase();
    match up.find(key) {
        Some(p) => {
            let s = &desc[p + key.len()..];
            s.split(')').next().unwrap_or("").to_string()
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_basic() {
        let dir = std::env::temp_dir().join("queries_tns_test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("tnsnames.ora");
        std::fs::write(
            &p,
            "# comentario\nDEV, DEV.WORLD =\n  (DESCRIPTION =\n    (ADDRESS = (PROTOCOL = TCP)(HOST = srv1)(PORT = 1521))\n    (CONNECT_DATA = (SERVICE_NAME = devdb))\n  )\nPRO=(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=srv2)(PORT=1521))(CONNECT_DATA=(SID=PRO)))\n",
        )
        .unwrap();
        let v = super::load(&p).unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].alias, "DEV");
        assert_eq!(v[0].host, "srv1");
        assert_eq!(v[0].service, "devdb");
        assert_eq!(v[2].service, "PRO");
    }
}
