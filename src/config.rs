use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::escriba::proveedor::FormatoSalida;

#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    pub servidor: ConfigServidor,
    pub rutas: ConfigRutas,
    pub vigilante: ConfigVigilante,
    pub fuentes: ConfigFuentes,
    pub exclusiones: ConfigExclusiones,
    #[serde(default)]
    pub escriba: Option<ConfigEscriba>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigEscriba {
    pub programa: String,
    pub argumentos: Vec<String>,
    pub formato: FormatoSalida,
    #[serde(default)]
    pub entorno: HashMap<String, String>,
    pub carpeta_trabajo: String,
    #[serde(default = "limite_seg_por_defecto")]
    pub limite_seg: u64,
    pub tope_tokens_diario: u64,
    #[serde(default = "trabajos_simultaneos_por_defecto")]
    pub trabajos_simultaneos: usize,
}

fn limite_seg_por_defecto() -> u64 {
    300
}

fn trabajos_simultaneos_por_defecto() -> usize {
    1
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigServidor {
    pub direccion: String,
    #[serde(default)]
    pub token_env: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigRutas {
    pub datos: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigVigilante {
    pub intervalo_conversaciones_seg: u64,
    pub intervalo_documentos_min: u64,
    pub dias_codex: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigFuentes {
    pub claude_code: String,
    pub codex: String,
    /// Base SQLite de OpenCode (`opencode.db`). Sin ella no se lee OpenCode.
    #[serde(default)]
    pub opencode: Option<String>,
    /// Origen de Antigravity. Sin él no se lee Antigravity.
    #[serde(default)]
    pub antigravity: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigExclusiones {
    pub patrones: Vec<String>,
    pub patrones_pruebas: Vec<String>,
}

impl Config {
    pub fn cargar(ruta: &Path) -> Result<Config> {
        let texto = fs::read_to_string(ruta)
            .with_context(|| format!("leer configuración {}", ruta.display()))?;
        let config: Config =
            toml::from_str(&texto).with_context(|| format!("interpretar configuración {}", ruta.display()))?;
        if let Some(escriba) = &config.escriba
            && escriba.trabajos_simultaneos == 0
        {
            bail!("trabajos_simultaneos debe ser al menos 1");
        }
        Ok(config)
    }

    pub fn resolver(&self, raiz: &Path, hogar: &Path, valor: &str) -> PathBuf {
        let ruta = match valor.strip_prefix("~/").or_else(|| valor.strip_prefix("~\\")) {
            Some(resto) => hogar.join(resto),
            None if valor == "~" => hogar.to_path_buf(),
            _ => PathBuf::from(valor),
        };
        if ruta.is_absolute() {
            ruta
        } else {
            std::path::absolute(raiz.join(&ruta)).unwrap_or_else(|_| raiz.join(&ruta))
        }
    }
}
