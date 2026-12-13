use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::escriba::proveedor::FormatoSalida;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Idioma {
    En,
    #[default]
    Es,
}

impl Idioma {
    pub fn codigo(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
        }
    }

    pub fn desde_codigo(codigo: &str) -> Option<Self> {
        match codigo.trim().to_ascii_lowercase().as_str() {
            "en" => Some(Self::En),
            "es" => Some(Self::Es),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub idioma: Idioma,
    pub servidor: ConfigServidor,
    pub rutas: ConfigRutas,
    pub vigilante: ConfigVigilante,
    pub fuentes: ConfigFuentes,
    pub exclusiones: ConfigExclusiones,
    #[serde(default)]
    pub escriba: Option<ConfigEscriba>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum ConfigPerfilEscriba {
    Comando {
        #[serde(default)]
        etiqueta: Option<String>,
        programa: String,
        #[serde(default)]
        argumentos: Vec<String>,
        #[serde(default = "formato_texto_por_defecto")]
        formato: FormatoSalida,
        #[serde(default)]
        entorno: HashMap<String, String>,
        #[serde(default)]
        carpeta_trabajo: Option<String>,
        #[serde(default)]
        limite_seg: Option<u64>,
    },
    Openai {
        #[serde(default)]
        etiqueta: Option<String>,
        modelo: String,
        #[serde(default)]
        url_base: Option<String>,
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default)]
        limite_seg: Option<u64>,
        #[serde(default)]
        max_tokens: Option<u32>,
        #[serde(default)]
        precio_entrada_1m: Option<f64>,
        #[serde(default)]
        precio_salida_1m: Option<f64>,
    },
    Anthropic {
        #[serde(default)]
        etiqueta: Option<String>,
        modelo: String,
        #[serde(default)]
        url_base: Option<String>,
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default)]
        limite_seg: Option<u64>,
        #[serde(default)]
        max_tokens: Option<u32>,
        #[serde(default)]
        precio_entrada_1m: Option<f64>,
        #[serde(default)]
        precio_salida_1m: Option<f64>,
    },
    Gemini {
        #[serde(default)]
        etiqueta: Option<String>,
        modelo: String,
        #[serde(default)]
        url_base: Option<String>,
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default)]
        limite_seg: Option<u64>,
        #[serde(default)]
        max_tokens: Option<u32>,
        #[serde(default)]
        precio_entrada_1m: Option<f64>,
        #[serde(default)]
        precio_salida_1m: Option<f64>,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConfigEscriba {
    #[serde(default)]
    pub programa: Option<String>,
    #[serde(default)]
    pub argumentos: Vec<String>,
    #[serde(default = "formato_texto_por_defecto")]
    pub formato: FormatoSalida,
    #[serde(default)]
    pub entorno: HashMap<String, String>,
    #[serde(default = "carpeta_trabajo_por_defecto")]
    pub carpeta_trabajo: String,
    #[serde(default = "limite_seg_por_defecto")]
    pub limite_seg: u64,
    #[serde(default = "tope_tokens_diario_por_defecto")]
    pub tope_tokens_diario: u64,
    #[serde(default = "trabajos_simultaneos_por_defecto")]
    pub trabajos_simultaneos: usize,
    #[serde(default)]
    pub perfil_activo: Option<String>,
    #[serde(default)]
    pub perfiles: BTreeMap<String, ConfigPerfilEscriba>,
}

fn formato_texto_por_defecto() -> FormatoSalida {
    FormatoSalida::Texto
}

fn carpeta_trabajo_por_defecto() -> String {
    "datos/escriba/trabajo".to_owned()
}

fn limite_seg_por_defecto() -> u64 {
    300
}

fn tope_tokens_diario_por_defecto() -> u64 {
    2_000_000
}

fn trabajos_simultaneos_por_defecto() -> usize {
    1
}

impl ConfigEscriba {
    /// Resuelve los perfiles disponibles (incluyendo `[escriba]` clásico como `"predeterminado"`)
    /// y valida identificadores, programas, modelos y URLs base.
    pub fn perfiles_efectivos(&self) -> Result<(String, BTreeMap<String, ConfigPerfilEscriba>)> {
        if self.trabajos_simultaneos == 0 {
            bail!("trabajos_simultaneos debe ser al menos 1");
        }
        if let Some(programa) = &self.programa
            && programa.trim().is_empty()
        {
            bail!("escriba.programa no puede estar vacío");
        }

        let mut perfiles = self.perfiles.clone();
        if let Some(programa) = self.programa.as_deref().map(str::trim)
            && !perfiles.contains_key("predeterminado")
        {
            perfiles.insert(
                "predeterminado".to_owned(),
                ConfigPerfilEscriba::Comando {
                    etiqueta: Some(etiqueta_comando_legado(programa, &self.argumentos)),
                    programa: programa.to_owned(),
                    argumentos: self.argumentos.clone(),
                    formato: self.formato,
                    entorno: self.entorno.clone(),
                    carpeta_trabajo: Some(self.carpeta_trabajo.clone()),
                    limite_seg: Some(self.limite_seg),
                },
            );
        }

        if perfiles.is_empty() {
            bail!(
                "El bloque [escriba] debe definir `programa` o al menos un perfil en `[escriba.perfiles.<nombre>]`."
            );
        }

        for (id, perfil) in &perfiles {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            {
                bail!(
                    "El identificador de perfil `{id}` solo puede usar letras ASCII, dígitos, `-`, `_` o `.`."
                );
            }
            validar_perfil(id, perfil)?;
        }

        let activo = match &self.perfil_activo {
            Some(activo) => {
                if !perfiles.contains_key(activo) {
                    bail!("El perfil activo `{activo}` no existe en `[escriba.perfiles]`.");
                }
                activo.clone()
            }
            None if perfiles.contains_key("predeterminado") => "predeterminado".to_owned(),
            None => perfiles.keys().next().cloned().expect("perfiles no vacíos"),
        };

        Ok((activo, perfiles))
    }
}

fn etiqueta_comando_legado(programa: &str, argumentos: &[String]) -> String {
    let base = Path::new(programa)
        .file_stem()
        .map_or_else(|| programa.to_owned(), |s| s.to_string_lossy().into_owned());
    let modelo = argumentos
        .windows(2)
        .find(|par| matches!(par[0].as_str(), "--model" | "-m"))
        .map(|par| par[1].trim())
        .filter(|m| !m.is_empty());
    match modelo {
        Some(modelo) => format!("{base} ({modelo})"),
        None => base,
    }
}

fn validar_perfil(id: &str, perfil: &ConfigPerfilEscriba) -> Result<()> {
    match perfil {
        ConfigPerfilEscriba::Comando { programa, .. } => {
            if programa.trim().is_empty() {
                bail!("El perfil `{id}` debe indicar `programa`.");
            }
        }
        ConfigPerfilEscriba::Openai {
            modelo,
            url_base,
            api_key_env,
            precio_entrada_1m,
            precio_salida_1m,
            ..
        }
        | ConfigPerfilEscriba::Anthropic {
            modelo,
            url_base,
            api_key_env,
            precio_entrada_1m,
            precio_salida_1m,
            ..
        }
        | ConfigPerfilEscriba::Gemini {
            modelo,
            url_base,
            api_key_env,
            precio_entrada_1m,
            precio_salida_1m,
            ..
        } => {
            if modelo.trim().is_empty() {
                bail!("El perfil `{id}` debe indicar `modelo`.");
            }
            if let Some(url) = url_base {
                let limpia = url.trim();
                if !(limpia.starts_with("http://") || limpia.starts_with("https://")) {
                    bail!("La url_base del perfil `{id}` debe empezar por http:// o https://.");
                }
            }
            if let Some(var) = api_key_env
                && var.trim().is_empty()
            {
                bail!("La variable api_key_env del perfil `{id}` no puede estar vacía.");
            }
            for (campo, valor) in [
                ("precio_entrada_1m", *precio_entrada_1m),
                ("precio_salida_1m", *precio_salida_1m),
            ] {
                if let Some(precio) = valor
                    && (!precio.is_finite() || precio < 0.0)
                {
                    bail!("{campo} del perfil `{id}` debe ser un número finito mayor o igual a 0.");
                }
            }
        }
    }
    Ok(())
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
        if let Some(escriba) = &config.escriba {
            escriba.perfiles_efectivos()?;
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
