use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use regex::{Regex, RegexSet};
use rusqlite::{OptionalExtension, types::ValueRef};
use serde_json::Value;

use super::{
    Conversacion, Lector, Lectura, Metadatos, Respuesta, Rol, SalidaPrueba, Tokens, abrir_base,
    abrir_lineas, archivos_con_extension, entradas, leer_lineas, tokens_de,
};
use crate::proyectos::ruta_dentro_de;

/// Lee las conversaciones de Antigravity (Gemini). Cada conversación es un candidato: su
/// transcripción `brain/<id>/.system_generated/logs/transcript.jsonl`. Junto a ella, los
/// artefactos `brain/<id>/*.md` se agregan al final como mensajes del asistente, y la base
/// `conversations/<id>.db` aporta solo el espacio de trabajo (la carpeta del proyecto).
///
/// Todo es de otra herramienta y está en uso: nada se escribe, y de la base solo se consultan
/// `trajectory_metadata_blob` y `executor_metadata`.
pub struct LectorAntigravity {
    /// Origen de Antigravity, normalmente `~/.gemini/antigravity`.
    pub raiz: PathBuf,
}

/// Inicio de toda URI de archivo, que en el blob va precedida por el largo de su campo.
const PREFIJO_URI: &[u8] = b"file:///";

/// Tablas de la base donde puede estar el espacio de trabajo, en el orden en que se recorren,
/// con la consulta de cada una.
const ORIGENES_DE_URI: [(&str, &str); 2] = [
    (
        "trajectory_metadata_blob",
        "SELECT data FROM trajectory_metadata_blob ORDER BY id",
    ),
    (
        "executor_metadata",
        "SELECT data FROM executor_metadata ORDER BY idx",
    ),
];

/// URI de una unidad de Windows cuando el largo del campo no sirve: termina en el primer byte
/// de control, espacio, comilla o signo de menor o mayor.
static URI_DE_UNIDAD: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(r#"(?-u)file:///[A-Za-z](?::|%3[Aa])/[^\x00-\x20"'<>]*"#)
        .expect("regex de URI válida")
});

/// Código de salida que la herramienta imprime tras la salida de un comando.
static CODIGO_DE_SALIDA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:command exited with code|exit code:?)\s*(-?\d+)")
        .expect("regex de código de salida válida")
});

static TAREA_EN_CURSO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)background task with task id:\s*([^\s\r\n]+)")
        .expect("regex de tarea en curso válida")
});

static TAREA_TERMINADA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)Task id "([^"]+)" finished with result:"#)
        .expect("regex de tarea terminada válida")
});

/// Herramienta con que se guardan las copias de Antigravity (`conversaciones/antigravity/`).
pub const HERRAMIENTA: &str = "antigravity";

impl Lector for LectorAntigravity {
    fn herramienta(&self) -> &'static str {
        HERRAMIENTA
    }

    /// Las transcripciones de las conversaciones cuyo espacio de trabajo cae dentro de alguna
    /// ubicación. Una conversación sin espacio de trabajo no se ofrece: no hay forma de saber
    /// de qué proyecto es. No hay límite de antigüedad, así que `candidatos_historicos` es lo
    /// mismo. La firma es la de la transcripción (`firma_de_archivo`).
    fn candidatos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        let mut candidatos = Vec::new();
        for entrada in entradas(&self.raiz.join("brain"))? {
            let entrada = entrada?;
            if !entrada.file_type()?.is_dir() {
                continue;
            }
            let transcripcion = ruta_de_transcripcion(&entrada.path());
            if !fs::symlink_metadata(&transcripcion).is_ok_and(|metadata| metadata.is_file()) {
                continue;
            }
            if es_subagente(&transcripcion) {
                continue;
            }
            let id = entrada.file_name().to_string_lossy().into_owned();
            match espacio_de_trabajo(&self.raiz, &id) {
                Ok(Some(espacio))
                    if ubicaciones
                        .iter()
                        .any(|ubicacion| ruta_dentro_de(&espacio, ubicacion)) =>
                {
                    candidatos.push(transcripcion);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        conversacion = %id,
                        "Se omitió una conversación de Antigravity cuya base no se pudo leer: {error:#}"
                    );
                }
            }
        }
        candidatos.sort();
        Ok(candidatos)
    }

    fn leer(&self, archivo: &Path, pruebas: &RegexSet) -> Result<Option<Conversacion>> {
        let carpeta = archivo
            .ancestors()
            .nth(3)
            .with_context(|| format!("candidato de Antigravity inválido: {}", archivo.display()))?;
        let id = carpeta
            .file_name()
            .map(|nombre| nombre.to_string_lossy().into_owned())
            .with_context(|| format!("candidato de Antigravity inválido: {}", archivo.display()))?;
        if es_subagente(archivo) {
            return Ok(None);
        }
        let Some(espacio) = espacio_de_trabajo(&self.raiz, &id)? else {
            return Ok(None);
        };

        let mut lectura = Lectura::nueva();
        let mut meta = Metadatos {
            sesion: id,
            cwd: Some(espacio),
            ..Metadatos::default()
        };
        // Una cola con una entrada por llamada de la última respuesta del modelo, en orden. Regla
        // del formato: cada llamada produce exactamente un paso `GENERIC` con su salida, en el
        // mismo orden, así que el i-ésimo `GENERIC` es de la i-ésima llamada. Solo las de
        // `run_command` llevan el id de su prueba; la salida de las demás se descarta. Si una
        // llamada falla, en su lugar aparece un `ERROR_MESSAGE` (sin ningún `GENERIC` tras esa
        // respuesta): la cola ya no es fiable, así que el `ERROR_MESSAGE` la vacía, y la siguiente
        // `PLANNER_RESPONSE` o `USER_INPUT` la reinicia. Perder la salida de una prueba es
        // aceptable; copiar la de otra herramienta no.
        let mut esperando: VecDeque<Option<String>> = VecDeque::new();
        let mut llamadas = 0_usize;
        let mut tareas_abiertas: HashMap<String, u64> = HashMap::new();
        let mut sig_sesion_tarea: u64 = 1;
        let mut inicio_transcripcion: Option<DateTime<Utc>> = None;
        let mut fin_transcripcion: Option<DateTime<Utc>> = None;
        leer_lineas(archivo, |paso| {
            let fecha = fecha_de_paso(&paso);
            if let Some(fecha) = fecha {
                if inicio_transcripcion.is_none() {
                    inicio_transcripcion = Some(fecha);
                }
                fin_transcripcion = Some(fin_transcripcion.map_or(fecha, |anterior| anterior.max(fecha)));
            }
            let texto = paso["content"].as_str().unwrap_or_default();
            match paso["type"].as_str() {
                Some("USER_INPUT") => {
                    esperando.clear();
                    cerrar_tarea_en_texto(&mut lectura, &mut tareas_abiertas, texto);
                    lectura.mensaje(Rol::Usuario, fecha, texto);
                }
                Some("SYSTEM_MESSAGE") => {
                    cerrar_tarea_en_texto(&mut lectura, &mut tareas_abiertas, texto);
                }
                Some("PLANNER_RESPONSE") => {
                    // El mensaje va antes que sus llamadas: las ediciones y pruebas se atribuyen
                    // al último mensaje emitido. `thinking` no se copia.
                    lectura.mensaje(Rol::Asistente, fecha, texto);
                    esperando = registrar_llamadas(&mut lectura, &paso, pruebas, &mut llamadas);
                }
                Some("ERROR_MESSAGE") => esperando.clear(),
                Some("GENERIC") => {
                    // Solo se copia la salida de una prueba. Cualquier otra se descarta, y una
                    // salida sin llamada pendiente también.
                    if let Some(Some(id)) = esperando.pop_front() {
                        let exit_code = CODIGO_DE_SALIDA
                            .captures(texto)
                            .and_then(|codigo| codigo[1].parse().ok());
                        let task_id = TAREA_EN_CURSO
                            .captures(texto)
                            .map(|captura| captura[1].to_owned());
                        let session_id = if exit_code.is_none()
                            && let Some(task_id) = task_id
                        {
                            let sesion = sig_sesion_tarea;
                            sig_sesion_tarea += 1;
                            tareas_abiertas.insert(task_id, sesion);
                            Some(sesion)
                        } else {
                            None
                        };
                        lectura.resultado(&id, |_| {
                            Respuesta::Resultados(vec![SalidaPrueba {
                                texto: texto.to_owned(),
                                exit_code,
                                session_id,
                            }])
                        });
                    } else {
                        cerrar_tarea_en_texto(&mut lectura, &mut tareas_abiertas, texto);
                    }
                }
                _ => {}
            }
            if let Some(modelo) = paso["model"].as_str().filter(|modelo| !modelo.is_empty()) {
                meta.modelo = Some(modelo.to_owned());
            }
            let uso = tokens_de(&paso);
            let cache_read = paso["cache_read_tokens"].as_u64();
            if uso.is_some() || cache_read.is_some() {
                let total = meta.tokens.get_or_insert_with(Tokens::default);
                if let Some(uso) = uso {
                    total.entrada = total.entrada.saturating_add(uso.entrada);
                    total.salida = total.salida.saturating_add(uso.salida);
                }
                if let Some(cache) = cache_read {
                    total.entrada = total.entrada.saturating_add(cache);
                }
            }
        })?;

        for artefacto in archivos_con_extension(carpeta, "md")? {
            let nombre = artefacto.file_name().unwrap_or_default().to_string_lossy();
            let modificado = fs::metadata(&artefacto)
                .and_then(|metadata| metadata.modified())
                .with_context(|| format!("leer la fecha de {}", artefacto.display()))?;
            let contenido = fs::read(&artefacto)
                .with_context(|| format!("leer {}", artefacto.display()))?;
            lectura.mensaje(
                Rol::Asistente,
                Some(DateTime::<Utc>::from(modificado)),
                &format!("Artefacto {nombre}\n\n{}", String::from_utf8_lossy(&contenido)),
            );
        }
        let Some(mut conversacion) = lectura.terminar(self.herramienta(), meta) else {
            return Ok(None);
        };
        if let Some(inicio) = inicio_transcripcion {
            conversacion.inicio = inicio;
        }
        if let Some(fin) = fin_transcripcion {
            conversacion.fin = conversacion.fin.max(fin);
        }
        Ok(Some(conversacion))
    }
}

/// Prefiere `brain/<id>/.system_generated/logs/transcript_full.jsonl` y cae a `transcript.jsonl`.
fn ruta_de_transcripcion(carpeta: &Path) -> PathBuf {
    let logs = carpeta.join(".system_generated").join("logs");
    let completa = logs.join("transcript_full.jsonl");
    if fs::symlink_metadata(&completa).is_ok_and(|metadata| metadata.is_file()) {
        completa
    } else {
        logs.join("transcript.jsonl")
    }
}

fn es_subagente(transcripcion: &Path) -> bool {
    let Ok(mut lector) = abrir_lineas(transcripcion) else {
        return false;
    };
    let mut linea = String::new();
    while lector.read_line(&mut linea).is_ok_and(|n| n > 0) {
        let limpia = linea.trim();
        if !limpia.is_empty()
            && let Ok(paso) = serde_json::from_str::<Value>(limpia)
        {
            return paso["type"].as_str() == Some("SYSTEM_MESSAGE")
                || (paso["source"].as_str() == Some("SYSTEM")
                    && paso["content"]
                        .as_str()
                        .is_some_and(|texto| texto.contains("sender=")));
        }
        linea.clear();
    }
    false
}

fn cerrar_tarea_en_texto(
    lectura: &mut Lectura,
    tareas_abiertas: &mut HashMap<String, u64>,
    texto: &str,
) {
    if tareas_abiertas.is_empty() {
        return;
    }
    for captura in TAREA_TERMINADA.captures_iter(texto) {
        let task_id = &captura[1];
        if let Some(sesion) = tareas_abiertas.remove(task_id) {
            let exit_code = CODIGO_DE_SALIDA
                .captures(texto)
                .and_then(|codigo| codigo[1].parse().ok());
            lectura.actualizar_proceso(
                sesion,
                SalidaPrueba {
                    texto: texto.to_owned(),
                    exit_code,
                    session_id: None,
                },
            );
        }
    }
}

fn cadena_arg(valor: &Value) -> Option<String> {
    let texto = valor.as_str()?;
    if texto.starts_with('"')
        && texto.ends_with('"')
        && let Ok(desenvuelta) = serde_json::from_str::<String>(texto)
    {
        return Some(desenvuelta);
    }
    Some(texto.to_owned())
}

fn fecha_de_paso(paso: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(paso["created_at"].as_str()?)
        .ok()
        .map(|fecha| fecha.to_utc())
}

/// Las llamadas a herramientas de una respuesta del modelo aportan las ediciones y los comandos
/// de prueba. Devuelve una entrada por llamada, en orden: el id de la prueba si es un
/// `run_command`, `None` si no. De las demás herramientas no se copia nada, ni su salida.
fn registrar_llamadas(
    lectura: &mut Lectura,
    paso: &Value,
    pruebas: &RegexSet,
    llamadas: &mut usize,
) -> VecDeque<Option<String>> {
    let mut esperando = VecDeque::new();
    for llamada in paso["tool_calls"].as_array().into_iter().flatten() {
        // Los argumentos llegan como un objeto o como un texto que contiene JSON.
        let decodificados = llamada["args"]
            .as_str()
            .and_then(|texto| serde_json::from_str::<Value>(texto).ok());
        let argumentos = decodificados.as_ref().unwrap_or(&llamada["args"]);
        let mut id = None;
        match llamada["name"].as_str() {
            Some("write_to_file" | "replace_file_content" | "multi_replace_file_content") => {
                if let Some(ruta) = cadena_arg(&argumentos["TargetFile"]) {
                    lectura.edicion(&ruta);
                }
            }
            Some("write_file" | "edit_file") => {
                if let Some(ruta) = cadena_arg(&argumentos["Path"]) {
                    lectura.edicion(&ruta);
                }
            }
            Some("run_command") => {
                if let Some(comando) = cadena_arg(&argumentos["CommandLine"]) {
                    *llamadas += 1;
                    let nuevo = format!("llamada-{llamadas}");
                    lectura.comando(&nuevo, &comando, pruebas);
                    id = Some(nuevo);
                }
            }
            _ => {}
        }
        esperando.push_back(id);
    }
    esperando
}

/// El espacio de trabajo de una conversación: la carpeta del proyecto, tal como la guarda su
/// base `conversations/<id>.db`. `None` si no hay base o no nombra ninguna carpeta fuera de la
/// de Antigravity.
///
/// Se recorren los blobs de `trajectory_metadata_blob` (por `id`) y después los de
/// `executor_metadata` (por `idx`). Son protobuf: la primera URI `file:///` que no cae dentro
/// de `raiz.parent()` (la carpeta `.gemini`, que guarda los recursos propios de Antigravity) es
/// el espacio de trabajo. Si la base está en uso y lo último que se escribió sigue en su WAL, no
/// se ve: la conversación aparece en una pasada posterior.
pub fn espacio_de_trabajo(raiz: &Path, id: &str) -> Result<Option<String>> {
    let base = raiz.join("conversations").join(format!("{id}.db"));
    if !base.is_file() {
        return Ok(None);
    }
    let conexion = abrir_base(&base, "Antigravity")?;
    let gemini = raiz
        .parent()
        .map(|carpeta| carpeta.to_string_lossy().into_owned());
    for (tabla, sql) in ORIGENES_DE_URI {
        let existe = conexion
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [tabla],
                |_| Ok(()),
            )
            .optional()
            .with_context(|| format!("consultar el esquema de {}", base.display()))?;
        if existe.is_none() {
            continue;
        }
        let mut consulta = conexion.prepare(sql)?;
        let mut filas = consulta.query([])?;
        while let Some(fila) = filas.next()? {
            let (ValueRef::Blob(blob) | ValueRef::Text(blob)) = fila.get_ref(0)? else {
                continue;
            };
            for uri in uris_de(blob) {
                let ruta = ruta_de_uri(uri);
                let dentro_de_gemini = gemini
                    .as_deref()
                    .is_some_and(|gemini| ruta_dentro_de(&ruta, gemini));
                if !ruta.trim().is_empty() && !dentro_de_gemini {
                    return Ok(Some(ruta));
                }
            }
        }
    }
    Ok(None)
}

/// Las URI `file:///` de un blob de protobuf, en el orden en que aparecen. La URI es un campo
/// de texto y el varint que lo precede da su largo.
fn uris_de(blob: &[u8]) -> Vec<&[u8]> {
    let mut uris = Vec::new();
    let mut desde = 0;
    while let Some(posicion) = blob[desde..]
        .windows(PREFIJO_URI.len())
        .position(|ventana| ventana == PREFIJO_URI)
    {
        let inicio = desde + posicion;
        let uri = largo_del_campo(blob, inicio)
            .map(|largo| &blob[inicio..inicio + largo])
            .or_else(|| {
                // El largo no sirve: se busca la URI con la regex, pegada a `inicio`.
                URI_DE_UNIDAD
                    .find(&blob[inicio..])
                    .filter(|coincidencia| coincidencia.start() == 0)
                    .map(|coincidencia| coincidencia.as_bytes())
            });
        desde = inicio + uri.map_or(PREFIJO_URI.len(), <[u8]>::len);
        uris.extend(uri);
    }
    uris
}

/// El largo del campo de texto que empieza en `inicio`, según el varint de 1 o 2 bytes que lo
/// precede. `None` si no hay tal varint (el último byte de un varint no tiene el bit alto) o el
/// largo se sale del blob.
fn largo_del_campo(blob: &[u8], inicio: usize) -> Option<usize> {
    let ultimo = usize::from(*blob.get(inicio.checked_sub(1)?)?);
    if ultimo >= 0x80 {
        return None;
    }
    let anterior = inicio
        .checked_sub(2)
        .and_then(|posicion| blob.get(posicion))
        .copied()
        .unwrap_or_default();
    let largo = if anterior >= 0x80 {
        usize::from(anterior & 0x7f) | (ultimo << 7)
    } else {
        ultimo
    };
    (largo >= PREFIJO_URI.len() && inicio + largo <= blob.len()).then_some(largo)
}

/// La ruta de una URI `file:///`: sin el prefijo y con los `%XX` decodificados.
fn ruta_de_uri(uri: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(uri.len());
    let mut resto = &uri[PREFIJO_URI.len().min(uri.len())..];
    while let Some((&byte, siguientes)) = resto.split_first() {
        let decodificado = (byte == b'%')
            .then(|| siguientes.get(..2))
            .flatten()
            .and_then(|par| {
                let alto = char::from(par[0]).to_digit(16)?;
                let bajo = char::from(par[1]).to_digit(16)?;
                u8::try_from(alto * 16 + bajo).ok()
            });
        if let Some(valor) = decodificado {
            bytes.push(valor);
            resto = &siguientes[2..];
        } else {
            bytes.push(byte);
            resto = siguientes;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
