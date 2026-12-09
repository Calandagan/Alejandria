use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::DateTime;
use regex::RegexSet;
use rusqlite::{OptionalExtension, Row};
use serde_json::Value;

use super::{
    Conversacion, Lector, Lectura, Metadatos, Respuesta, Rol, SalidaPrueba, Tokens, abrir_base,
};
use crate::proyectos::ruta_dentro_de;

/// Lee las sesiones de OpenCode de su base SQLite. Cada sesión es un candidato virtual
/// `<base>#<id de sesión>`: `firma` y `leer` separan la ruta por el último `#`.
///
/// La base es de otra herramienta y está en uso: se abre siempre en solo lectura y solo se
/// consultan las tablas `session`, `message` y `part`.
pub struct LectorOpenCode {
    /// Ruta de `opencode.db`.
    pub base: PathBuf,
}

/// Herramienta con que se guardan las copias de OpenCode (`conversaciones/opencode/`).
pub const HERRAMIENTA: &str = "opencode";

impl Lector for LectorOpenCode {
    fn herramienta(&self) -> &'static str {
        HERRAMIENTA
    }

    /// Las sesiones cuyo directorio cae dentro de alguna ubicación. No hay límite de antigüedad,
    /// así que `candidatos_historicos` es lo mismo.
    fn candidatos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        if !self.base.is_file() {
            return Ok(Vec::new());
        }
        let conexion = abrir_base(&self.base, "OpenCode")?;
        let mut consulta = conexion.prepare("SELECT id, directory FROM session")?;
        let sesiones = consulta.query_map([], |fila| {
            Ok((fila.get::<_, String>(0)?, fila.get::<_, Option<String>>(1)?))
        })?;
        let mut candidatos = Vec::new();
        for sesion in sesiones {
            let (id, directorio) = sesion.context("leer las sesiones de OpenCode")?;
            let dentro = directorio.is_some_and(|directorio| {
                ubicaciones
                    .iter()
                    .any(|ubicacion| ruta_dentro_de(&directorio, ubicacion))
            });
            if dentro {
                candidatos.push(PathBuf::from(format!("{}#{id}", self.base.display())));
            }
        }
        candidatos.sort();
        Ok(candidatos)
    }

    /// Fecha de actualización de la sesión y cuántas partes tiene: una parte nueva cambia la
    /// firma aunque la fecha de la sesión no se mueva. `None` si la sesión no existe.
    fn firma(&self, candidato: &Path) -> Result<Option<(i64, i64)>> {
        let Some((base, id)) = separar(candidato) else {
            return Ok(None);
        };
        if !base.is_file() {
            return Ok(None);
        }
        abrir_base(&base, "OpenCode")?
            .query_row(
                "SELECT time_updated, (SELECT COUNT(*) FROM part WHERE session_id = session.id)
                 FROM session WHERE id = ?1",
                [&id],
                |fila| Ok((fila.get(0)?, fila.get(1)?)),
            )
            .optional()
            .with_context(|| format!("consultar la sesión {id} de OpenCode"))
    }

    fn leer(&self, archivo: &Path, pruebas: &RegexSet) -> Result<Option<Conversacion>> {
        let (base, id) = separar(archivo)
            .with_context(|| format!("candidato de OpenCode inválido: {}", archivo.display()))?;
        let conexion = abrir_base(&base, "OpenCode")?;
        let sesion = conexion
            .query_row(
                "SELECT directory, time_created, time_updated FROM session WHERE id = ?1",
                [&id],
                |fila| {
                    Ok((
                        fila.get::<_, Option<String>>(0)?,
                        fila.get::<_, i64>(1)?,
                        fila.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .with_context(|| format!("consultar la sesión {id} de OpenCode"))?;
        let Some((directorio, creada, actualizada)) = sesion else {
            return Ok(None);
        };

        let mut lectura = Lectura::nueva();
        let mut meta = Metadatos {
            sesion: id.clone(),
            cwd: directorio,
            ..Metadatos::default()
        };
        let mut consulta_mensajes = conexion.prepare(
            "SELECT id, time_created, data FROM message WHERE session_id = ?1
             ORDER BY time_created, id",
        )?;
        let mut consulta_partes = conexion
            .prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created, id")?;
        let mut mensajes = consulta_mensajes.query([&id])?;
        while let Some(fila) = mensajes.next()? {
            let id_mensaje: String = fila.get(0)?;
            let creado: i64 = fila.get(1)?;
            let Some(datos) = json_de_columna(fila, 2)? else {
                continue;
            };
            let rol = match datos["role"].as_str() {
                Some("user") => Rol::Usuario,
                Some("assistant") => Rol::Asistente,
                _ => continue,
            };
            if rol == Rol::Asistente {
                if let Some(modelo) = datos["modelID"].as_str() {
                    meta.modelo = Some(modelo.to_owned());
                }
                sumar_tokens(&mut meta.tokens, &datos["tokens"]);
            }

            let mut partes = Vec::new();
            let mut filas = consulta_partes.query([&id_mensaje])?;
            while let Some(fila) = filas.next()? {
                partes.extend(json_de_columna(fila, 0)?);
            }
            // El mensaje va antes que sus llamadas: las ediciones y pruebas se atribuyen al
            // último mensaje emitido. Del razonamiento y de los demás tipos no se copia nada. Los
            // textos sintéticos los inyecta OpenCode, por ejemplo la salida de `read` al mencionar
            // un archivo con @: son contenido de archivos, no lo que escribió la persona.
            let texto = partes
                .iter()
                .filter(|parte| parte["type"].as_str() == Some("text"))
                .filter(|parte| parte["synthetic"].as_bool() != Some(true))
                .filter_map(|parte| parte["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            lectura.mensaje(rol, DateTime::from_timestamp_millis(creado), &texto);
            for parte in &partes {
                match parte["type"].as_str() {
                    Some("tool") => registrar_herramienta(&mut lectura, parte, pruebas),
                    Some("patch") => {
                        for ruta in parte["files"].as_array().into_iter().flatten() {
                            if let Some(ruta) = ruta.as_str() {
                                lectura.edicion(ruta);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let Some(mut conversacion) = lectura.terminar(self.herramienta(), meta) else {
            return Ok(None);
        };
        if let Some(inicio) = DateTime::from_timestamp_millis(creada) {
            conversacion.inicio = inicio;
        }
        if let Some(fin) = DateTime::from_timestamp_millis(actualizada) {
            conversacion.fin = fin;
        }
        Ok(Some(conversacion))
    }
}

/// Separa `<base>#<id de sesión>` por el último `#`: la ruta de la base puede contener otros.
fn separar(candidato: &Path) -> Option<(PathBuf, String)> {
    let texto = candidato.to_string_lossy();
    let (base, id) = texto.rsplit_once('#')?;
    Some((PathBuf::from(base), id.to_owned()))
}

/// El JSON de una columna de texto. `None` si no es un JSON válido: una fila ilegible se salta.
fn json_de_columna(fila: &Row<'_>, columna: usize) -> Result<Option<Value>> {
    let texto: String = fila.get(columna)?;
    Ok(serde_json::from_str(&texto).ok())
}

fn sumar_tokens(acumulado: &mut Option<Tokens>, uso: &Value) {
    let entrada = uso["input"].as_u64();
    let salida = uso["output"].as_u64();
    if entrada.is_some() || salida.is_some() {
        let acumulado = acumulado.get_or_insert_with(Tokens::default);
        acumulado.entrada = acumulado.entrada.saturating_add(entrada.unwrap_or_default());
        acumulado.salida = acumulado.salida.saturating_add(salida.unwrap_or_default());
    }
}

/// Una llamada a herramienta aporta las ediciones (`edit` y `write`) y los comandos de prueba
/// de `bash`, con su salida y su código de salida. De las demás herramientas no se copia nada,
/// ni siquiera su salida.
fn registrar_herramienta(lectura: &mut Lectura, parte: &Value, pruebas: &RegexSet) {
    let estado = &parte["state"];
    let entrada = &estado["input"];
    match parte["tool"].as_str() {
        Some("edit" | "write") => {
            if let Some(ruta) = entrada["filePath"].as_str() {
                lectura.edicion(ruta);
            }
        }
        Some("bash") => {
            let Some(comando) = entrada["command"].as_str() else {
                return;
            };
            let id = parte["callID"].as_str().unwrap_or_default();
            lectura.comando(id, comando, pruebas);
            lectura.resultado(id, |_| {
                let metadatos = &estado["metadata"];
                let texto = metadatos["output"]
                    .as_str()
                    .or_else(|| estado["output"].as_str())
                    .unwrap_or_default();
                Respuesta::Resultados(vec![SalidaPrueba {
                    texto: texto.to_owned(),
                    exit_code: metadatos["exit"].as_i64(),
                    session_id: None,
                }])
            });
        }
        _ => {}
    }
}
