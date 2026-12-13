mod javascript;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use regex::{Regex, RegexSet};
use serde_json::Value;

use super::{
    Conversacion, Lector, Lectura, Metadatos, Paso, Respuesta, Rol, SalidaPrueba, abrir_lineas,
    entradas, fecha_de, fragmentos_texto, leer_lineas, sesion_de_archivo, tokens_de,
};
use crate::proyectos::ruta_dentro_de;

pub struct LectorCodex {
    pub raiz: PathBuf,
    /// Carpeta de sesiones archivadas (`archived_sessions`), si existe.
    pub archivadas: Option<PathBuf>,
    /// Antigüedad máxima, en días, de las sesiones que el modo vivo considera.
    pub dias: u32,
}

/// Etiqueta corta que el JS antepone a un JSON: `FOCUSED {"exit_code":1,…}` o `FOCUSED: {…}`.
static ETIQUETA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[A-Za-z_][A-Za-z0-9_-]{0,30}:?\s*").expect("regex de etiqueta válida")
});

/// Encabezado que `exec` antepone al texto que imprime el JS: `Script completed`, el tiempo
/// de pared y `Output:`. No es salida del comando.
static ENCABEZADO_DE_SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A[ \t]*Script completed[^\r\n]*\r?\n(?:[^\r\n]*\r?\n){0,3}?Output:[ \t]*(?:\r?\n|\z)",
    )
    .expect("regex de encabezado válida")
});

/// Línea completa con el código de salida que el JS imprime aparte: `exit_code=1` o
/// `exit_code: 1`. Una mención a media línea no es el código de la llamada.
static CODIGO_DE_SALIDA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[ \t]*exit_code[ \t]*[=:][ \t]*(-?\d+)[ \t]*\r?$\n?")
        .expect("regex de código de salida válida")
});

static PROCESO_SALIO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^[ \t]*Process exited with code[ \t]+(-?\d+)[ \t]*\r?$\n?")
        .expect("regex de salida de proceso válida")
});

static RUTA_EDITADA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\*\*\* (?:Update|Add|Delete) File: (.+)").expect("regex de ruta editada válida")
});

/// Cuando un `exec` o un `wait` tarda más que `yield_time_ms`, Codex devuelve solo este
/// aviso: la celda sigue corriendo y sus resultados llegan después, por un `wait`.
static CELDA_EN_CURSO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^Script running with cell ID (\d+)").expect("regex de celda en curso válida")
});

impl LectorCodex {
    /// Las sesiones `.jsonl` y `.jsonl.zst` de `raiz` y de `archivadas` cuyo `cwd` cae dentro de
    /// alguna ubicación, ordenadas. Con `desde`, solo las modificadas desde esa fecha.
    fn sesiones(&self, ubicaciones: &[String], desde: Option<SystemTime>) -> Result<Vec<PathBuf>> {
        let mut encontradas = Vec::new();
        for carpeta in std::iter::once(&self.raiz).chain(&self.archivadas) {
            recorrer_sesiones(carpeta, &mut encontradas)?;
        }
        let mut archivos = Vec::new();
        for (ruta, modificada) in encontradas {
            if desde.is_some_and(|minima| modificada < minima) {
                continue;
            }
            match cwd_de_sesion_codex(&ruta) {
                Ok(Some(cwd))
                    if ubicaciones
                        .iter()
                        .any(|ubicacion| ruta_dentro_de(&cwd, ubicacion)) =>
                {
                    archivos.push(ruta);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        ruta = %ruta.display(),
                        "Se omitió una sesión de Codex cuya primera línea no se pudo leer: {error:#}"
                    );
                }
            }
        }
        archivos.sort();
        Ok(archivos)
    }
}

/// Junta, con su fecha de modificación, los `.jsonl` y `.jsonl.zst` de `carpeta` y de sus
/// subcarpetas. No sigue enlaces.
fn recorrer_sesiones(carpeta: &Path, sesiones: &mut Vec<(PathBuf, SystemTime)>) -> Result<()> {
    for entrada in entradas(carpeta)? {
        let entrada = entrada?;
        let tipo = entrada.file_type()?;
        let ruta = entrada.path();
        if tipo.is_dir() {
            recorrer_sesiones(&ruta, sesiones)?;
        } else if tipo.is_file() && es_archivo_de_sesion(&ruta) {
            let modificada = entrada
                .metadata()
                .and_then(|metadata| metadata.modified())
                .with_context(|| format!("leer la fecha de {}", ruta.display()))?;
            sesiones.push((ruta, modificada));
        }
    }
    Ok(())
}

fn es_archivo_de_sesion(ruta: &Path) -> bool {
    let nombre = ruta
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    nombre.ends_with(".jsonl") || nombre.ends_with(".jsonl.zst")
}

/// El `cwd` de una sesión de Codex: `session_meta.payload.cwd` de su primera línea. Solo lee esa
/// línea. `None` si la primera línea no es un `session_meta` con `cwd`.
pub fn cwd_de_sesion_codex(archivo: &Path) -> Result<Option<String>> {
    let mut lector = abrir_lineas(archivo)?;
    let mut linea = Vec::new();
    lector
        .read_until(b'\n', &mut linea)
        .with_context(|| format!("leer {}", archivo.display()))?;
    let Ok(linea) = serde_json::from_slice::<Value>(&linea) else {
        return Ok(None);
    };
    if linea["type"].as_str() != Some("session_meta") {
        return Ok(None);
    }
    Ok(linea["payload"]["cwd"].as_str().map(str::to_owned))
}

/// Herramienta con que se guardan las copias de Codex (`conversaciones/codex/`).
pub const HERRAMIENTA: &str = "codex";

impl Lector for LectorCodex {
    fn herramienta(&self) -> &'static str {
        HERRAMIENTA
    }

    /// Las sesiones modificadas en los últimos `dias` días, sin importar en qué carpeta de fecha
    /// estén: una sesión reanudada sigue en la carpeta del día en que empezó.
    fn candidatos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        let desde =
            SystemTime::now().checked_sub(Duration::from_secs(u64::from(self.dias) * 86_400));
        self.sesiones(ubicaciones, desde)
    }

    fn candidatos_historicos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        self.sesiones(ubicaciones, None)
    }

    fn leer(&self, archivo: &Path, pruebas: &RegexSet) -> Result<Option<Conversacion>> {
        let mut lectura = Lectura::nueva();
        let mut meta = Metadatos {
            sesion: sesion_de_archivo(archivo),
            ..Metadatos::default()
        };
        let mut vio_sesion = false;
        let mut vio_contexto = false;
        leer_lineas(archivo, |linea| {
            let carga = &linea["payload"];
            let tipo = carga["type"].as_str();
            let mut reconocido = false;
            match linea["type"].as_str() {
                Some("session_meta") => {
                    if !vio_sesion {
                        vio_sesion = true;
                        if let Some(id) = carga["id"].as_str() {
                            meta.sesion = id.to_owned();
                        }
                        if let Some(cwd) = carga["cwd"].as_str() {
                            meta.cwd = Some(cwd.to_owned());
                        }
                    }
                    reconocido = true;
                }
                Some("turn_context") => {
                    if !vio_contexto {
                        meta.modelo = carga["model"].as_str().map(str::to_owned);
                        vio_contexto = true;
                    }
                    reconocido = true;
                }
                Some("event_msg") if tipo == Some("token_count") => {
                    if let Some(uso) = tokens_de(&carga["info"]["total_token_usage"]) {
                        meta.tokens = Some(uso);
                        reconocido = true;
                    }
                }
                Some("response_item") => match tipo {
                    Some("message") => {
                        if let Some(rol) = match carga["role"].as_str() {
                            Some("user") => Some(Rol::Usuario),
                            Some("assistant") => Some(Rol::Asistente),
                            _ => None,
                        } {
                            let texto = fragmentos_texto(&carga["content"], &["input_text", "output_text"])
                                .filter(|fragmento| rol != Rol::Usuario || !texto_inyectado(fragmento))
                                .collect::<Vec<_>>()
                                .join("\n");
                            lectura.mensaje(rol, fecha_de(&linea), &texto);
                            reconocido = true;
                        }
                    }
                    Some("custom_tool_call") => {
                        reconocido = llamada_personalizada(&mut lectura, carga, pruebas);
                    }
                    Some("function_call") => {
                        reconocido = llamada_de_funcion(&mut lectura, carga, pruebas);
                    }
                    Some("local_shell_call") => {
                        reconocido = llamada_local(&mut lectura, carga, pruebas);
                    }
                    Some(tipo) if tipo.ends_with("_output") => {
                        if let (Some(id), Some(salida)) =
                            (carga["call_id"].as_str(), carga.get("output"))
                        {
                            lectura.resultado(id, |pasos| respuesta(salida, pasos));
                            reconocido = true;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            meta.contar(tipo_contador(&linea), reconocido);
        })?;
        tracing::info!(
            reconocidos = ?meta.reconocidos,
            no_reconocidos = ?meta.no_reconocidos,
            "Diagnóstico de eventos de una copia Codex"
        );
        Ok(lectura.terminar(self.herramienta(), meta))
    }
}

fn tipo_contador(linea: &Value) -> String {
    let tipo = linea["type"].as_str().unwrap_or("<sin_tipo>");
    if matches!(tipo, "response_item" | "event_msg") {
        let subtipo = linea["payload"]["type"].as_str().unwrap_or("<sin_tipo>");
        if matches!(subtipo, "function_call" | "custom_tool_call") {
            let nombre = linea["payload"]["name"].as_str().unwrap_or("<sin_nombre>");
            return format!("{tipo}/{subtipo}/{nombre}");
        }
        return format!("{tipo}/{subtipo}");
    }
    tipo.to_owned()
}

fn llamada_personalizada(lectura: &mut Lectura, carga: &Value, pruebas: &RegexSet) -> bool {
    let Some(entrada) = carga["input"].as_str() else {
        return false;
    };
    match carga["name"].as_str() {
        Some("exec") => {
            let guion = javascript::leer(entrada);
            let mut pasos = Vec::new();
            for accion in &guion.acciones {
                match accion {
                    javascript::Accion::Comando(comando) => pasos.push(Paso::Comando(comando)),
                    javascript::Accion::Consulta(sesion) => pasos.push(Paso::Consulta(*sesion)),
                    javascript::Accion::Parche(parche) => registrar_parche(lectura, parche),
                }
            }
            if let Some(id) = carga["call_id"].as_str() {
                lectura.pasos(id, pasos, guion.en_paralelo, pruebas);
                true
            } else {
                false
            }
        }
        Some("apply_patch") => {
            registrar_parche(lectura, entrada);
            true
        }
        _ => false,
    }
}

fn llamada_de_funcion(lectura: &mut Lectura, carga: &Value, pruebas: &RegexSet) -> bool {
    let argumentos = &carga["arguments"];
    let decodificados = argumentos
        .as_str()
        .and_then(|texto| serde_json::from_str::<Value>(texto).ok());
    let entrada = decodificados.as_ref().unwrap_or(argumentos);
    if carga["name"].as_str() == Some("apply_patch") {
        let mut reconocida = false;
        if let Some(parche) = entrada.as_str() {
            registrar_parche(lectura, parche);
            reconocida = true;
        }
        if let Some(campos) = entrada.as_object() {
            for parche in campos.values().filter_map(Value::as_str) {
                registrar_parche(lectura, parche);
                reconocida = true;
            }
        }
        return reconocida;
    }
    if carga["name"].as_str() == Some("wait") {
        // `cell_id` llega como cadena o como número según la versión.
        let celda = entrada["cell_id"]
            .as_u64()
            .or_else(|| entrada["cell_id"].as_str()?.trim().parse().ok());
        if let (Some(id), Some(celda)) = (carga["call_id"].as_str(), celda) {
            lectura.retomar_celda(celda, id);
            return true;
        }
        return false;
    }
    if carga["name"].as_str() == Some("write_stdin") {
        let sesion = entrada["session_id"]
            .as_u64()
            .or_else(|| entrada["session_id"].as_str()?.trim().parse().ok());
        if let (Some(id), Some(sesion)) = (carga["call_id"].as_str(), sesion) {
            lectura.pasos(id, [Paso::Consulta(sesion)], false, pruebas);
            return true;
        }
        return false;
    }
    let comando = ["command", "cmd", "code"]
        .iter()
        .find_map(|campo| valor_comando(&entrada[campo]))
        .or_else(|| valor_comando(entrada));
    if let (Some(id), Some(comando)) = (carga["call_id"].as_str(), comando) {
        lectura.comando(id, &comando, pruebas);
        true
    } else {
        false
    }
}

fn llamada_local(lectura: &mut Lectura, carga: &Value, pruebas: &RegexSet) -> bool {
    let comando = valor_comando(&carga["action"]["command"])
        .or_else(|| valor_comando(&carga["command"]));
    if let (Some(id), Some(comando)) = (carga["call_id"].as_str(), comando) {
        lectura.comando(id, &comando, pruebas);
        true
    } else {
        false
    }
}

fn valor_comando(valor: &Value) -> Option<String> {
    if let Some(texto) = valor.as_str() {
        return Some(texto.to_owned());
    }
    let lista = valor.as_array()?;
    let partes: Vec<&str> = lista.iter().filter_map(Value::as_str).collect();
    if partes.is_empty() {
        return None;
    }
    if partes.len() >= 3 {
        let prog = partes[0].rsplit(['/', '\\']).next().unwrap_or(partes[0]).to_ascii_lowercase();
        let bandera = partes[1].to_ascii_lowercase();
        let es_shell = matches!(prog.as_str(), "bash" | "sh" | "zsh" | "bash.exe" | "sh.exe")
            && matches!(bandera.as_str(), "-c" | "-lc")
            || matches!(prog.as_str(), "powershell" | "pwsh" | "powershell.exe" | "pwsh.exe")
                && matches!(bandera.as_str(), "-command" | "-c")
            || matches!(prog.as_str(), "cmd" | "cmd.exe") && bandera == "/c";
        if es_shell {
            return Some(partes[2..].join(" "));
        }
    }
    Some(partes.join(" "))
}

fn texto_inyectado(texto: &str) -> bool {
    let texto = texto.trim_start();
    [
        "<environment_context>",
        "<permissions instructions>",
        "<INSTRUCTIONS>",
        "<collaboration_mode>",
    ]
    .iter()
    .any(|prefijo| texto.starts_with(prefijo))
}

fn registrar_parche(lectura: &mut Lectura, parche: &str) {
    for coincidencia in RUTA_EDITADA.captures_iter(parche) {
        let ruta = coincidencia[1]
            .split(['"', '`', '\r'])
            .next()
            .unwrap_or_default();
        let ruta = ruta
            .split_once(r"\n")
            .map_or(ruta, |(ruta, _)| ruta)
            .trim_end();
        if !ruta.is_empty() {
            lectura.edicion(ruta);
        }
    }
}

/// `pasos` es cuántas herramientas pidió el JS de la llamada. Un texto plano solo se atribuye
/// cuando es una: con varias no hay forma de saber qué parte es de cuál.
fn respuesta(salida: &Value, pasos: usize) -> Respuesta {
    let (estructuradas, texto) = analizar(salida);
    if !estructuradas.is_empty() {
        return Respuesta::Resultados(estructuradas);
    }
    if let Some(celda) = CELDA_EN_CURSO
        .captures(&texto)
        .and_then(|aviso| aviso[1].parse().ok())
    {
        return Respuesta::Celda(celda);
    }
    if pasos == 1 {
        return Respuesta::Resultados(vec![salida_en_texto(texto)]);
    }
    Respuesta::Resultados(Vec::new())
}

/// Salida de una sola herramienta impresa como texto plano, con el código aparte:
/// ``text(r.output); text(`exit_code=${r.exit_code}`)``. La línea del código se quita del
/// texto para que no ocupe lugar en el extracto. Si hay varias, vale la última: es la que
/// imprime el JS tras la salida, y la salida misma podría citar otras.
fn salida_en_texto(mut texto: String) -> SalidaPrueba {
    let codigo = CODIGO_DE_SALIDA
        .captures_iter(&texto)
        .filter_map(|linea| Some((linea.get(0)?.range(), linea[1].parse::<i64>().ok()?)))
        .last()
        .or_else(|| {
            PROCESO_SALIO
                .captures_iter(&texto)
                .filter_map(|linea| Some((linea.get(0)?.range(), linea[1].parse::<i64>().ok()?)))
                .last()
        });
    let exit_code = codigo.map(|(rango, codigo)| {
        texto.replace_range(rango, "");
        codigo
    });
    SalidaPrueba {
        texto,
        exit_code,
        session_id: None,
    }
}

/// Separa las salidas estructuradas, en el orden de las llamadas, del texto plano.
///
/// Con varias herramientas, `exec` entrega los resultados como un arreglo en un fragmento o
/// como un objeto por fragmento. El texto plano (`Script completed...`) solo sirve cuando no
/// hay ninguna salida estructurada.
fn analizar(salida: &Value) -> (Vec<SalidaPrueba>, String) {
    let mut estructuradas = Vec::new();
    desenvolver(salida, &mut estructuradas);
    if !estructuradas.is_empty() {
        return (estructuradas, String::new());
    }
    let fragmentos: Vec<_> =
        fragmentos_texto(salida, &["input_text", "output_text", "text"]).collect();
    for fragmento in &fragmentos {
        if let Some(valor) = json_de(fragmento) {
            desenvolver(&valor, &mut estructuradas);
        }
    }
    // El encabezado del script no es salida del comando. Un fragmento que era solo el
    // encabezado desaparece, para no dejar una línea vacía al unir.
    let texto = fragmentos
        .iter()
        .filter_map(|fragmento| match ENCABEZADO_DE_SCRIPT.find(fragmento) {
            Some(encabezado) => {
                Some(&fragmento[encabezado.end()..]).filter(|resto| !resto.is_empty())
            }
            None => Some(*fragmento),
        })
        .collect::<Vec<_>>()
        .join("\n");
    (estructuradas, texto)
}

/// JSON de un fragmento, tal cual o precedido por una etiqueta corta (`FOCUSED {…}`) que el JS
/// pone para distinguir qué llamada imprimió. Tras la etiqueta debe haber un objeto o un arreglo
/// válido hasta el final: un texto cualquiera que mencione llaves no cuenta.
fn json_de(fragmento: &str) -> Option<Value> {
    if let Ok(valor) = serde_json::from_str(fragmento) {
        return Some(valor);
    }
    let etiqueta = ETIQUETA.find(fragmento)?;
    serde_json::from_str::<Value>(&fragmento[etiqueta.end()..])
        .ok()
        .filter(|valor| valor.is_object() || valor.is_array())
}

/// Agrega las salidas de un valor: arreglos y objetos `{status, value}` de
/// `Promise.allSettled`, u objetos con `output` directo.
fn desenvolver(valor: &Value, salidas: &mut Vec<SalidaPrueba>) {
    match valor {
        Value::Array(lista) => lista.iter().for_each(|valor| desenvolver(valor, salidas)),
        Value::Object(_) => match valor["status"].as_str() {
            Some("fulfilled") => salidas.push(salida_cumplida(&valor["value"])),
            Some("rejected") => salidas.push(SalidaPrueba {
                texto: match &valor["reason"] {
                    Value::String(motivo) => motivo.clone(),
                    Value::Null => String::new(),
                    otro => otro.to_string(),
                },
                ..SalidaPrueba::default()
            }),
            _ => {
                if let Some(texto) = valor["output"].as_str() {
                    salidas.push(SalidaPrueba {
                        texto: texto.to_owned(),
                        exit_code: valor["exit_code"].as_i64(),
                        session_id: valor["session_id"].as_u64(),
                    });
                }
            }
        },
        _ => {}
    }
}

/// Una llamada cumplida siempre ocupa su posición, aunque su valor no traiga `output`.
fn salida_cumplida(valor: &Value) -> SalidaPrueba {
    SalidaPrueba {
        texto: valor["output"]
            .as_str()
            .or_else(|| valor.as_str())
            .unwrap_or_default()
            .to_owned(),
        exit_code: valor["exit_code"].as_i64(),
        session_id: valor["session_id"].as_u64(),
    }
}
