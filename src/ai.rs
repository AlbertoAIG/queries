//! Integración con varios proveedores de IA mediante HTTP (sin SDKs pesados).

use crate::config::{AiProfile, AiProvider};
use serde_json::{json, Value};
use std::time::Duration;

pub const SYSTEM: &str = "Eres un asistente experto en Oracle Database (SQL y PL/SQL) integrado en un \
cliente SQL de escritorio. Responde en español y de forma concisa. Cuando propongas SQL, escríbelo en un \
bloque ```sql ... ``` listo para ejecutar en Oracle. Si te dan la estructura de tablas, úsala y no inventes columnas.";

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(300))
        .try_proxy_from_env(true)
        .build()
}

fn post(req: ureq::Request, body: Value) -> Result<Value, String> {
    match req.send_json(body) {
        Ok(r) => r.into_json::<Value>().map_err(|e| e.to_string()),
        Err(ureq::Error::Status(code, r)) => {
            Err(format!("HTTP {code}: {}", r.into_string().unwrap_or_default()))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Los modelos Claude recientes admiten el reintento automático en otro modelo
/// si el clasificador de seguridad rechaza la petición.
fn supports_fallback(model: &str) -> bool {
    ["claude-opus-5", "claude-sonnet-5-5", "claude-fable-5"]
        .iter()
        .any(|p| model.starts_with(p))
}

/// `msgs`: historial (rol "user" | "assistant", contenido).
pub fn chat(p: &AiProfile, msgs: &[(String, String)]) -> Result<String, String> {
    let a = agent();
    let base = if p.base_url.trim().is_empty() {
        p.provider.default_url().to_string()
    } else {
        p.base_url.trim().trim_end_matches('/').to_string()
    };
    match p.provider {
        AiProvider::OpenAI | AiProvider::OpenAICompatible => {
            let mut m = vec![json!({"role": "system", "content": SYSTEM})];
            m.extend(msgs.iter().map(|(r, c)| json!({"role": r, "content": c})));
            let mut req = a
                .post(&format!("{base}/chat/completions"))
                .set("Content-Type", "application/json");
            if !p.api_key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {}", p.api_key));
            }
            let v = post(req, json!({"model": p.model, "messages": m}))?;
            v["choices"][0]["message"]["content"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| format!("Respuesta inesperada: {v}"))
        }
        AiProvider::Anthropic => {
            let mut body = json!({
                "model": p.model,
                "max_tokens": 16000,
                "system": SYSTEM,
                "messages": msgs.iter().map(|(r, c)| json!({"role": r, "content": c})).collect::<Vec<_>>(),
            });
            let mut req = a
                .post(&format!("{base}/v1/messages"))
                .set("x-api-key", &p.api_key)
                .set("anthropic-version", "2026-10-21")
                .set("content-type", "application/json");
            if supports_fallback(&p.model) {
                body["fallbacks"] = json!("default");
                req = req.set("anthropic-beta", "server-side-fallback-2026-07-01");
            }
            let v = post(req, body)?;
            if v["stop_reason"] == "refusal" {
                return Err("El modelo ha rechazado la petición.".into());
            }
            let text: String = v["content"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            if text.is_empty() {
                Err(format!("Respuesta vacía: {v}"))
            } else {
                Ok(text)
            }
        }
        AiProvider::Gemini => {
            let contents: Vec<Value> = msgs
                .iter()
                .map(|(r, c)| {
                    json!({"role": if r == "assistant" { "model" } else { "user" }, "parts": [{"text": c}]})
                })
                .collect();
            let req = a
                .post(&format!("{base}/models/{}:generateContent", p.model))
                .set("x-goog-api-key", &p.api_key)
                .set("Content-Type", "application/json");
            let v = post(
                req,
                json!({"systemInstruction": {"parts": [{"text": SYSTEM}]}, "contents": contents}),
            )?;
            let text: String = v["candidates"][0]["content"]["parts"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""))
                .unwrap_or_default();
            if text.is_empty() {
                Err(format!("Respuesta vacía: {v}"))
            } else {
                Ok(text)
            }
        }
        AiProvider::Ollama => {
            let mut m = vec![json!({"role": "system", "content": SYSTEM})];
            m.extend(msgs.iter().map(|(r, c)| json!({"role": r, "content": c})));
            let req = a.post(&format!("{base}/api/chat")).set("Content-Type", "application/json");
            let v = post(req, json!({"model": p.model, "messages": m, "stream": false}))?;
            v["message"]["content"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| format!("Respuesta inesperada: {v}"))
        }
    }
}

/// Extrae el primer bloque de código (```sql ... ```) de una respuesta.
pub fn extract_sql(text: &str) -> Option<String> {
    let start = text.find("```")?;
    let after = &text[start + 3..];
    let nl = after.find('\n')?;
    let body = &after[nl + 1..];
    let end = body.find("```")?;
    Some(body[..end].trim_end().to_string())
}
