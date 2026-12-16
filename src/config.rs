//! Configuración persistente (JSON en %APPDATA%\Queries) y sesión de pestañas.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum AiProvider {
    Anthropic,
    OpenAI,
    Gemini,
    Ollama,
    OpenAICompatible,
}

impl AiProvider {
    pub const ALL: [AiProvider; 5] = [
        AiProvider::Anthropic,
        AiProvider::OpenAI,
        AiProvider::Gemini,
        AiProvider::Ollama,
        AiProvider::OpenAICompatible,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            AiProvider::Anthropic => "Anthropic (Claude)",
            AiProvider::OpenAI => "OpenAI",
            AiProvider::Gemini => "Google Gemini",
            AiProvider::Ollama => "Ollama (local)",
            AiProvider::OpenAICompatible => "Compatible OpenAI (Mistral, DeepSeek, Groq, LM Studio…)",
        }
    }

    pub fn default_url(&self) -> &'static str {
        match self {
            AiProvider::Anthropic => "https://api.anthropic.com",
            AiProvider::OpenAI => "https://api.openai.com/v1",
            AiProvider::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            AiProvider::Ollama => "http://localhost:11434",
            AiProvider::OpenAICompatible => "http://localhost:1234/v1",
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            AiProvider::Anthropic => "claude-opus-5-5",
            AiProvider::OpenAI => "gpt-5",
            AiProvider::Gemini => "gemini-2.5-pro",
            AiProvider::Ollama => "llama3.1",
            AiProvider::OpenAICompatible => "",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AiProfile {
    pub name: String,
    pub provider: AiProvider,
    pub api_key: String,
    pub model: String,
    /// Vacío = URL por defecto del proveedor.
    pub base_url: String,
}

impl Default for AiProfile {
    fn default() -> Self {
        AiProfile::new(AiProvider::Anthropic, "Claude")
    }
}

impl AiProfile {
    pub fn new(p: AiProvider, name: &str) -> Self {
        AiProfile {
            name: name.to_string(),
            provider: p,
            api_key: String::new(),
            model: p.default_model().to_string(),
            base_url: String::new(),
        }
    }
}

/// Un "entorno": alias TNS + usuario (DEV, PRE, PRO…).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct EnvProfile {
    pub id: u64,
    pub name: String,
    pub tns_alias: String,
    pub user: String,
    pub password: String,
    pub save_password: bool,
    pub color: [u8; 3],
    pub autocommit: bool,
}

impl Default for EnvProfile {
    fn default() -> Self {
        EnvProfile {
            id: 0,
            name: "Nuevo entorno".into(),
            tns_alias: String::new(),
            user: String::new(),
            password: String::new(),
            save_password: false,
            color: [0x3b, 0x82, 0xf6],
            autocommit: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub tnsnames_path: String,
    /// Carpeta del Instant Client / cliente Oracle de 32 bits (opcional si ya está en el PATH).
    pub oracle_client_dir: String,
    pub sql_folder: String,
    pub dark: bool,
    pub font_size: f32,
    /// Límite de filas por consulta (None = traer todo)
    pub max_rows: Option<usize>,
    pub envs: Vec<EnvProfile>,
    pub ai: Vec<AiProfile>,
    pub ai_active: usize,
    pub show_left: bool,
    pub show_ai: bool,
    /// Panel de resultados visible
    pub show_results: bool,
    /// Ajuste de línea en el editor (sin scroll horizontal)
    pub word_wrap: bool,
    pub syntax_dark: crate::highlight::SyntaxColors,
    pub syntax_light: crate::highlight::SyntaxColors,
    /// Filas alternas en los resultados
    pub grid_striped: bool,
    pub stripe_dark: [u8; 3],
    pub stripe_light: [u8; 3],
    /// Programa para abrir textos largos (p. ej. Notepad++). Vacío = Bloc de notas.
    pub external_editor: String,
}

impl Config {
    pub fn syntax(&self) -> &crate::highlight::SyntaxColors {
        if self.dark { &self.syntax_dark } else { &self.syntax_light }
    }
    pub fn stripe(&self) -> [u8; 3] {
        if self.dark { self.stripe_dark } else { self.stripe_light }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            tnsnames_path: crate::tns::default_path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            oracle_client_dir: String::new(),
            sql_folder: String::new(),
            dark: true,
            font_size: 14.0,
            max_rows: Some(500),
            envs: Vec::new(),
            ai: vec![
                AiProfile::new(AiProvider::Anthropic, "Claude"),
                AiProfile::new(AiProvider::OpenAI, "OpenAI"),
                AiProfile::new(AiProvider::Gemini, "Gemini"),
                AiProfile::new(AiProvider::Ollama, "Ollama local"),
            ],
            ai_active: 0,
            show_left: true,
            show_ai: false,
            show_results: true,
            word_wrap: false,
            syntax_dark: crate::highlight::SyntaxColors::dark(),
            syntax_light: crate::highlight::SyntaxColors::light(),
            grid_striped: true,
            stripe_dark: [0x26, 0x2a, 0x33],
            stripe_light: [0xee, 0xf3, 0xfa],
            external_editor: String::new(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let d = base.join("Queries");
    // La app se llamaba Queries: conservar sus entornos y sesión
    let old = base.join("Queries");
    if !d.exists() && old.is_dir() {
        let _ = std::fs::create_dir_all(&d);
        for f in ["config.json", "session.json"] {
            let _ = std::fs::copy(old.join(f), d.join(f));
        }
    }
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn load() -> Config {
    std::fs::read_to_string(config_dir().join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(cfg: &Config) {
    let mut c = cfg.clone();
    for e in &mut c.envs {
        if !e.save_password {
            e.password.clear();
        }
    }
    if let Ok(s) = serde_json::to_string_pretty(&c) {
        let _ = std::fs::write(config_dir().join("config.json"), s);
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SessionTab {
    pub title: String,
    pub path: Option<String>,
    /// Contenido sólo si la pestaña no tiene fichero o tiene cambios sin guardar.
    pub content: Option<String>,
    pub env: Option<u64>,
}

pub fn load_session() -> Session {
    std::fs::read_to_string(config_dir().join("session.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_session(s: &Session) {
    if let Ok(j) = serde_json::to_string(s) {
        let _ = std::fs::write(config_dir().join("session.json"), j);
    }
}
