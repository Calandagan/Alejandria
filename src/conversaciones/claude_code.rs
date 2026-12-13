use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::Result;
use regex::{Regex, RegexSet};

use super::{
    Conversacion, Lector, Lectura, Metadatos, Respuesta, Rol, SalidaPrueba, Tokens,
    archivos_con_extension, bloques, entradas, fecha_de, fragmentos_texto, leer_lineas,
    sesion_de_archivo, textos, tokens_de,
};

pub struct LectorClaudeCode {
    pub raiz: PathBuf,
}

pub fn codificar_carpeta_claude(ruta: &str) -> String {
    ruta.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Herramienta con que se guardan las copias de Claude Code (`conversaciones/claude_code/`).
pub const HERRAMIENTA: &str = "claude_code";

static CODIGO_DE_SALIDA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:exit code|exited with code)[:\s]+(-?\d+)")
        .expect("regex de código de salida válida")
});

impl Lector for LectorClaudeCode {
    fn herramienta(&self) -> &'static str {
        HERRAMIENTA
    }

    fn candidatos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        let prefijos: Vec<_> = ubicaciones
            .iter()
            .map(|ruta| ruta.trim_end_matches(['/', '\\']))
            .filter(|ruta| !ruta.is_empty())
            .map(|ruta| codificar_carpeta_claude(ruta).to_ascii_lowercase())
            .collect();
        let mut archivos = Vec::new();
        for entrada in entradas(&self.raiz)? {
            let entrada = entrada?;
            let nombre = entrada.file_name().to_string_lossy().to_ascii_lowercase();
            if prefijos.iter().any(|prefijo| nombre.starts_with(prefijo))
                && entrada.file_type()?.is_dir()
            {
                archivos.extend(archivos_con_extension(&entrada.path(), "jsonl")?);
            }
        }
        archivos.sort();
        Ok(archivos)
    }

    fn leer(&self, archivo: &Path, pruebas: &RegexSet) -> Result<Option<Conversacion>> {
        let mut lectura = Lectura::nueva();
        let mut meta = Metadatos {
            sesion: sesion_de_archivo(archivo),
            ..Metadatos::default()
        };
        let mut vio_asistente = false;
        let mut usos_por_id = HashMap::new();
        leer_lineas(archivo, |linea| {
            let lateral = linea["isSidechain"].as_bool();
            if lateral == Some(true) {
                return;
            }
            for (destino, campo) in [(&mut meta.cwd, "cwd"), (&mut meta.rama, "gitBranch")] {
                if destino.is_none() {
                    *destino = linea[campo].as_str().map(str::to_owned);
                }
            }
            let rol = match linea["type"].as_str() {
                Some("user") => Rol::Usuario,
                Some("assistant") => Rol::Asistente,
                _ => return,
            };
            let mensaje = &linea["message"];
            if rol == Rol::Asistente {
                if !vio_asistente {
                    meta.modelo = mensaje["model"].as_str().map(str::to_owned);
                    vio_asistente = true;
                }
                let uso = tokens_con_cache(&mensaje["usage"]);
                if let Some(id) = mensaje["id"].as_str() {
                    if let Some(uso) = uso {
                        usos_por_id.insert(id.to_owned(), Some(uso));
                    }
                } else if let Some(uso) = uso {
                    sumar_uso(&mut meta.tokens, uso);
                }
            }
            let contenido = &mensaje["content"];
            let omitir_texto = rol == Rol::Usuario
                && (linea["isMeta"].as_bool() == Some(true)
                    || linea["isCompactSummary"].as_bool() == Some(true));
            if !omitir_texto {
                let texto = fragmentos_texto(contenido, &["text"])
                    .filter(|texto| rol != Rol::Usuario || !texto_inyectado(texto))
                    .collect::<Vec<_>>()
                    .join("\n");
                lectura.mensaje(rol, fecha_de(&linea), &texto);
            }
            for bloque in bloques(contenido) {
                match (rol, bloque["type"].as_str()) {
                    (Rol::Asistente, Some("tool_use")) => {
                        let entrada = &bloque["input"];
                        match bloque["name"].as_str() {
                            Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit") => {
                                if let Some(ruta) = entrada["file_path"]
                                    .as_str()
                                    .or_else(|| entrada["notebook_path"].as_str())
                                {
                                    lectura.edicion(ruta);
                                }
                            }
                            Some("Bash" | "PowerShell") => {
                                if let (Some(id), Some(comando)) =
                                    (bloque["id"].as_str(), entrada["command"].as_str())
                                {
                                    lectura.comando(id, comando, pruebas);
                                }
                            }
                            _ => {}
                        }
                    }
                    (Rol::Usuario, Some("tool_result")) => {
                        if let Some(id) = bloque["tool_use_id"].as_str() {
                            let texto = textos(&bloque["content"], &["text", "output_text"]);
                            let exit_code = bloque["exitCode"]
                                .as_i64()
                                .or_else(|| {
                                    CODIGO_DE_SALIDA
                                        .captures(&texto)
                                        .and_then(|c| c[1].parse().ok())
                                })
                                .or_else(|| {
                                    (bloque["is_error"].as_bool() == Some(true)).then_some(1)
                                })
                                .or_else(|| linea["toolUseResult"]["exitCode"].as_i64());
                            lectura.resultado(id, |_| {
                                Respuesta::Resultados(vec![SalidaPrueba {
                                    texto,
                                    exit_code,
                                    session_id: None,
                                }])
                            });
                        }
                    }
                    _ => {}
                }
            }
        })?;
        for uso in usos_por_id.into_values().flatten() {
            sumar_uso(&mut meta.tokens, uso);
        }
        Ok(lectura.terminar(self.herramienta(), meta))
    }
}

fn tokens_con_cache(uso: &serde_json::Value) -> Option<Tokens> {
    let mut tokens = tokens_de(uso);
    for campo in ["cache_creation_input_tokens", "cache_read_input_tokens"] {
        if let Some(cache) = uso[campo].as_u64() {
            let tokens = tokens.get_or_insert_with(Tokens::default);
            tokens.entrada = tokens.entrada.saturating_add(cache);
        }
    }
    tokens
}

fn sumar_uso(acumulado: &mut Option<Tokens>, uso: Tokens) {
    let acumulado = acumulado.get_or_insert_with(Tokens::default);
    acumulado.entrada = acumulado.entrada.saturating_add(uso.entrada);
    acumulado.salida = acumulado.salida.saturating_add(uso.salida);
}

fn texto_inyectado(texto: &str) -> bool {
    let texto = texto.trim_start();
    [
        "<task-notification>",
        "<wake>",
        "<relay>",
        "<system-reminder>",
        "<local-command-stdout>",
        "<local-command-caveat>",
    ]
    .iter()
    .any(|prefijo| texto.starts_with(prefijo))
}
