use std::collections::HashMap;
use std::fs;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;

use super::proceso::{GrupoProcesos, aplicar_prioridad_sin_ventana, matar_arbol};
use crate::config::{Config, ConfigEscriba, Idioma};
use crate::indice::Uso;
use crate::secretos::Filtro;

/// Lo que se lee de stdout del proveedor: una respuesta de modelo cabe de sobra.
const TOPE_STDOUT: u64 = 8 * 1024 * 1024;
/// Lo que se lee de stderr: solo sirve para explicar un fallo.
const TOPE_STDERR: u64 = 1024 * 1024;
/// Cuánto se espera a los hilos lectores una vez terminado o muerto el proveedor.
const PLAZO_LECTORES: Duration = Duration::from_secs(5);
const LINEAS_DE_ERROR: usize = 20;
const CARACTERES_DE_ERROR: usize = 4_000;
static CONTADOR_SUBCARPETAS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FormatoSalida {
    Texto,
    ClaudeJson,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Respuesta {
    pub texto: String,
    pub uso: Uso,
}

/// Fallos de la llamada al proveedor que se reintentan con la espera de disponibilidad.
#[derive(Debug)]
pub(crate) enum ErrorDisponibilidad {
    Proceso(String),
    Claude(ErrorClaude),
}

#[derive(Debug)]
pub(crate) struct ErrorClaude {
    mensaje: String,
    uso: Option<Uso>,
}

impl ErrorClaude {
    pub(crate) fn uso_en(error: &anyhow::Error) -> Option<&Uso> {
        let claude = error.downcast_ref::<Self>().or_else(|| {
            match error.downcast_ref::<ErrorDisponibilidad>()? {
                ErrorDisponibilidad::Claude(claude) => Some(claude),
                ErrorDisponibilidad::Proceso(_) => None,
            }
        })?;
        claude.uso.as_ref()
    }
}

impl fmt::Display for ErrorClaude {
    fn fmt(&self, salida: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(salida, "Claude informó un error: {}", self.mensaje)
    }
}

impl std::error::Error for ErrorClaude {}

impl fmt::Display for ErrorDisponibilidad {
    fn fmt(&self, salida: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Proceso(mensaje) => salida.write_str(mensaje),
            Self::Claude(error) => error.fmt(salida),
        }
    }
}

impl std::error::Error for ErrorDisponibilidad {}

fn senal_de_disponibilidad(mensaje: &str) -> bool {
    static SENALES: LazyLock<regex::RegexSet> = LazyLock::new(|| {
        regex::RegexSet::new([
            r"(?i)\b(?:http|status|code|error)(?:\s+|\s*:\s*)(?:429|529)\b",
            r"(?i)\b(?:overloaded|overloaded_error|too many requests)\b",
            r"(?i)\b(?:rate|usage)[ _-]+limit(?:s|ed|ing)?(?:_error|_exceeded)?\b|\b(?:hit your limit|limit reached)\b",
            r"(?i)\b(?:límite de (?:tasa|uso)|sobrecarga)\b",
            r"(?i)\b(?:getaddrinfo|EAI_AGAIN|ENOTFOUND|ECONNRESET|ECONNREFUSED|ETIMEDOUT)\b",
            r"(?i)\b(?:network (?:error|unreachable|failure)|fetch failed|socket hang up)\b",
            r"(?i)\b(?:failed to connect|could not connect|unable to connect|connection (?:reset|refused|aborted|closed|failed|error)|timed out)\b",
            r"(?i)\b(?:error de red|error de conexión|conexión (?:rechazada|restablecida|agotada)|timeout de la conexión)\b",
        ]).expect("señales de disponibilidad válidas")
    });
    SENALES.is_match(mensaje)
}

pub trait Proveedor: Send + Sync {
    fn nombre(&self) -> String;
    fn completar(&self, instrucciones: &str) -> Result<Respuesta>;

    /// Borra las subcarpetas de llamadas que una caída pudo dejar a medias y devuelve cuántas
    /// borró. El servidor la llama al arrancar, con el puerto ya tomado: que el puerto esté
    /// ocupado por este proceso prueba que no corre otra instancia cuyas llamadas vivas se
    /// pudieran borrar por error. Un proveedor sin carpeta de trabajo no tiene nada que borrar.
    fn borrar_llamadas_huerfanas(&self) -> Result<usize> {
        Ok(0)
    }

    /// Si el proveedor controla el idioma de salida en caliente (como `SelectorProveedor`),
    /// devuelve ese idioma para que `Escriba` lo use en lugar del estático de `Config`.
    fn idioma_override(&self) -> Option<Idioma> {
        None
    }
}

pub struct ProveedorComando {
    pub programa: String,
    pub argumentos: Vec<String>,
    pub entorno: Vec<(String, String)>,
    pub carpeta_trabajo: PathBuf,
    pub formato: FormatoSalida,
    pub limite_seg: u64,
}

impl ProveedorComando {
    pub fn desde(c: &ConfigEscriba, config: &Config, raiz: &Path) -> ProveedorComando {
        Self::desde_campos(
            c.programa.as_deref().unwrap_or(""),
            &c.argumentos,
            &c.entorno,
            &c.carpeta_trabajo,
            c.formato,
            c.limite_seg,
            config,
            raiz,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn desde_campos(
        programa: &str,
        argumentos: &[String],
        entorno: &HashMap<String, String>,
        carpeta_trabajo: &str,
        formato: FormatoSalida,
        limite_seg: u64,
        config: &Config,
        raiz: &Path,
    ) -> ProveedorComando {
        let hogar = hogar_usuario();
        let programa_ruta = PathBuf::from(programa);
        let programa_resuelto = if programa_ruta.is_absolute()
            || programa.starts_with("~/")
            || programa.starts_with("~\\")
            || programa.contains('/')
            || programa.contains('\\')
        {
            config
                .resolver(raiz, &hogar, programa)
                .to_string_lossy()
                .into_owned()
        } else {
            programa.to_owned()
        };
        ProveedorComando {
            programa: programa_resuelto,
            argumentos: argumentos.to_vec(),
            entorno: entorno
                .iter()
                .map(|(clave, valor)| (clave.clone(), valor.clone()))
                .collect(),
            carpeta_trabajo: config.resolver(raiz, &hogar, carpeta_trabajo),
            formato,
            limite_seg,
        }
    }

    /// La subcarpeta propia de esta llamada, dentro de `carpeta_trabajo`, y su limpieza. Cada
    /// llamada corre en una carpeta distinta para que dos proveedores simultáneos no vean los
    /// archivos del otro; al soltar la limpieza, la subcarpeta se borra entera.
    fn carpeta_de_llamada(&self) -> Result<(PathBuf, CarpetaTemporal)> {
        fs::create_dir_all(&self.carpeta_trabajo).with_context(|| {
            format!("crear la carpeta de trabajo del proveedor: {}", self.carpeta_trabajo.display())
        })?;
        for _ in 0..100 {
            let numero = CONTADOR_SUBCARPETAS.fetch_add(1, Ordering::Relaxed);
            let ruta = self
                .carpeta_trabajo
                .join(format!("llamada-{}-{numero}", std::process::id()));
            match fs::create_dir(&ruta) {
                Ok(()) => return Ok((ruta.clone(), CarpetaTemporal { ruta })),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("crear la subcarpeta de trabajo del proveedor: {}", ruta.display())
                    });
                }
            }
        }
        bail!("no se pudo reservar una subcarpeta de trabajo junto a {}", self.carpeta_trabajo.display())
    }

    fn ejecutar(&self, instrucciones: &str) -> Result<(String, bool)> {
        // La limpieza se declara antes que el grupo de procesos: al salir de `ejecutar` se
        // suelta después que él, con el proveedor y su árbol ya cerrados.
        let (carpeta_trabajo, _limpieza) = self.carpeta_de_llamada()?;
        let instrucciones = Filtro::nuevo().filtrar(instrucciones).texto;
        let mut comando = Command::new(&self.programa);
        comando
            .args(&self.argumentos)
            .current_dir(&carpeta_trabajo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (clave, valor) in &self.entorno {
            comando.env(clave, valor);
        }
        aplicar_prioridad_sin_ventana(&mut comando);
        let mut hijo = comando
            .spawn()
            .with_context(|| format!("iniciar proveedor {}", self.programa))?;
        // Justo después del `spawn`: el grupo mata a todos los descendientes, aunque `taskkill /T`
        // no los alcance. Al terminar `ejecutar` se suelta, y con él cualquier proceso vivo.
        let grupo = GrupoProcesos::con(&hijo);

        let mut entrada = hijo.stdin.take().context("abrir stdin del proveedor")?;
        let salida = hijo.stdout.take().context("abrir stdout del proveedor")?;
        let error = hijo.stderr.take().context("abrir stderr del proveedor")?;
        let bytes_entrada = instrucciones.into_bytes();
        // Los tres hilos entregan su resultado por un canal y nadie los espera sin límite: un
        // nieto que conserve los pipes heredados no puede colgar al proveedor.
        let entrada = en_hilo(move || -> io::Result<()> {
            entrada.write_all(&bytes_entrada)?;
            entrada.flush()
        });
        let salida = en_hilo(move || leer_con_tope(salida, TOPE_STDOUT));
        let error = en_hilo(move || leer_con_tope(error, TOPE_STDERR));

        let inicio = Instant::now();
        let limite = Duration::from_secs(self.limite_seg.max(1));
        let estado = loop {
            match hijo.try_wait() {
                Ok(Some(estado)) => break estado,
                Ok(None) if inicio.elapsed() < limite => thread::sleep(Duration::from_millis(20)),
                Ok(None) => {
                    matar_arbol(&mut hijo, grupo.as_ref());
                    let plazo = Instant::now() + PLAZO_LECTORES;
                    let abandonados: Vec<_> = [
                        recibir(&salida, plazo, "stdout").err(),
                        recibir(&error, plazo, "stderr").err(),
                        recibir(&entrada, plazo, "stdin").err(),
                    ]
                    .into_iter()
                    .flatten()
                    .map(|error| error.to_string())
                    .collect();
                    let detalle = if abandonados.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", abandonados.join("; "))
                    };
                    bail!(
                        "el proveedor excedió el límite de {} segundos{detalle}", self.limite_seg
                    );
                }
                Err(error) => {
                    matar_arbol(&mut hijo, grupo.as_ref());
                    return Err(error).context("esperar al proveedor");
                }
            }
        };
        // El proveedor ya terminó: lo que haya dejado vivo se cierra con el grupo, y así sus
        // pipes también se cierran y los lectores ven el fin de la salida.
        drop(grupo);

        let plazo = Instant::now() + PLAZO_LECTORES;
        let resultado_entrada = recibir(&entrada, plazo, "stdin");
        let salida = recibir(&salida, plazo, "stdout");
        let error = recibir(&error, plazo, "stderr");
        let stderr_indisponible = matches!(&error, Ok(Ok(lectura))
            if senal_de_disponibilidad(&String::from_utf8_lossy(&lectura.bytes)));
        if !estado.success() {
            let indisponible = matches!(estado.code(), Some(429 | 529)) || stderr_indisponible;
            if self.formato == FormatoSalida::ClaudeJson
                && let Ok(Ok(lectura)) = &salida
                && lectura.descartados == 0
                && let Err(error) = parsear_claude_con_stderr(&String::from_utf8_lossy(&lectura.bytes), indisponible)
                && (error.is::<ErrorClaude>() || error.is::<ErrorDisponibilidad>())
            {
                return Err(error).with_context(|| format!("el proveedor terminó con {estado}"));
            }
            let detalle = match error {
                Ok(Ok(lectura)) => detalle_de_error(&lectura),
                Ok(Err(error)) => format!("(no se pudo leer stderr: {error})"),
                Err(error) => format!("({error})"),
            };
            let mensaje = format!("el proveedor terminó con {estado}: {detalle}");
            if indisponible {
                bail!(ErrorDisponibilidad::Proceso(mensaje));
            }
            bail!("{mensaje}");
        }
        resultado_entrada?.context("escribir las instrucciones del proveedor")?;
        let salida = salida?.context("leer stdout del proveedor")?;
        // Una respuesta cortada a medias no es una respuesta: seguir con ella daría un JSON roto
        // o, peor, un texto que parece completo.
        if salida.descartados > 0 {
            bail!(
                "la salida del proveedor superó el tope de {} MiB: se descartaron {} bytes",
                TOPE_STDOUT / (1024 * 1024),
                salida.descartados
            );
        }
        Ok((String::from_utf8_lossy(&salida.bytes).into_owned(), stderr_indisponible))
    }
}

/// Borra las subcarpetas `llamada-<pid>-<n>` que queden en `carpeta_trabajo`: son de llamadas
/// interrumpidas, porque la limpieza al soltar la llamada no alcanzó a correr. Solo esas
/// subcarpetas; cualquier otra cosa de la carpeta queda intacta. Una carpeta que no existe aún
/// no es un error, y una subcarpeta que no se pueda borrar se anota y no detiene a las demás.
fn borrar_subcarpetas_de_llamada(carpeta_trabajo: &Path) -> Result<usize> {
    let entradas = match fs::read_dir(carpeta_trabajo) {
        Ok(entradas) => entradas,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("leer la carpeta de trabajo del proveedor: {}", carpeta_trabajo.display())
            });
        }
    };
    let mut borradas = 0;
    for entrada in entradas {
        let entrada = match entrada {
            Ok(entrada) => entrada,
            Err(error) => {
                tracing::warn!(
                    "No se pudo leer una entrada de {}: {error}",
                    carpeta_trabajo.display()
                );
                continue;
            }
        };
        let Some(pid) = pid_de_subcarpeta_de_llamada(&entrada.file_name()) else {
            continue;
        };
        if !entrada.file_type().is_ok_and(|tipo| tipo.is_dir()) {
            continue;
        }
        if super::proceso::proceso_vivo(pid) {
            continue;
        }
        match fs::remove_dir_all(entrada.path()) {
            Ok(()) => borradas += 1,
            Err(error) => tracing::warn!(
                ruta = %entrada.path().display(),
                "No se pudo borrar la subcarpeta de trabajo huérfana: {error}"
            ),
        }
    }
    Ok(borradas)
}

/// Si un nombre sigue el patrón de subcarpeta de llamada (`llamada-<pid>-<n>`, con pid y
/// número numéricos, como los crea `carpeta_de_llamada`), devuelve su `pid`.
fn pid_de_subcarpeta_de_llamada(nombre: &std::ffi::OsStr) -> Option<u32> {
    let nombre = nombre.to_str()?;
    let resto = nombre.strip_prefix("llamada-")?;
    let (pid, numero) = resto.split_once('-')?;
    if pid.is_empty()
        || !pid.bytes().all(|byte| byte.is_ascii_digit())
        || numero.is_empty()
        || !numero.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    pid.parse().ok()
}

/// Una subcarpeta de trabajo por llamada: existe mientras dura la llamada y se borra al
/// soltarla, también si la llamada sale por error.
struct CarpetaTemporal {
    ruta: PathBuf,
}

impl Drop for CarpetaTemporal {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.ruta) {
            tracing::warn!(
                ruta = %self.ruta.display(),
                "No se pudo borrar la subcarpeta de trabajo del proveedor: {error}"
            );
        }
    }
}

/// Lo leído de un pipe: hasta el tope, y cuántos bytes se descartaron después.
struct Lectura {
    bytes: Vec<u8>,
    descartados: u64,
}

/// Lee hasta `tope` bytes y descarta el resto. Se sigue leyendo (sin guardar) hasta el fin: si no,
/// el proveedor se bloquearía al llenar el pipe y nunca terminaría.
fn leer_con_tope(mut lector: impl Read, tope: u64) -> io::Result<Lectura> {
    let mut bytes = Vec::new();
    lector.by_ref().take(tope).read_to_end(&mut bytes)?;
    let descartados = io::copy(&mut lector, &mut io::sink())?;
    Ok(Lectura { bytes, descartados })
}

/// Ejecuta `trabajo` en un hilo aparte y devuelve el canal por el que entrega su resultado.
fn en_hilo<T: Send + 'static>(trabajo: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (emisor, receptor) = mpsc::channel();
    thread::spawn(move || {
        // Si nadie espera ya el resultado (se abandonó el hilo), no hay a quién avisar.
        let _ = emisor.send(trabajo());
    });
    receptor
}

/// Espera el resultado de un hilo hasta `plazo`. Lo que no llegue a tiempo se abandona: el hilo
/// termina solo cuando el pipe se cierre.
fn recibir<T>(receptor: &Receiver<T>, plazo: Instant, que: &str) -> Result<T> {
    match receptor.recv_timeout(plazo.saturating_duration_since(Instant::now())) {
        Ok(valor) => Ok(valor),
        Err(RecvTimeoutError::Timeout) => {
            bail!("no se terminó de leer {que} a tiempo y se abandonó el hilo lector")
        }
        Err(RecvTimeoutError::Disconnected) => bail!("falló el hilo que atiende {que} del proveedor"),
    }
}

/// Las últimas líneas de stderr, filtradas, con un tope de caracteres y la nota de si se cortó.
fn detalle_de_error(lectura: &Lectura) -> String {
    let texto = String::from_utf8_lossy(&lectura.bytes);
    let texto = Filtro::nuevo().filtrar(&texto).texto;
    let mut detalle = ultimas_lineas(&texto, LINEAS_DE_ERROR);
    if detalle.chars().count() > CARACTERES_DE_ERROR {
        let inicio = detalle
            .char_indices()
            .rev()
            .nth(CARACTERES_DE_ERROR - 1)
            .map_or(0, |(indice, _)| indice);
        detalle = format!("…{}", &detalle[inicio..]);
    }
    if lectura.descartados > 0 {
        detalle.push_str(&format!(
            "\n[stderr truncado: se leyó 1 MiB y se descartaron {} bytes]",
            lectura.descartados
        ));
    }
    detalle
}

impl Proveedor for ProveedorComando {
    /// Solo el nombre del archivo, sin ruta ni extensión (`claude`): el nombre termina en el
    /// autor de git de cada entrada, y la ruta puede llevar `C:\Users\…`.
    fn nombre(&self) -> String {
        Path::new(&self.programa)
            .file_stem()
            .map_or_else(|| "proveedor".to_owned(), |nombre| nombre.to_string_lossy().into_owned())
    }

    fn completar(&self, instrucciones: &str) -> Result<Respuesta> {
        let (texto, stderr_indisponible) = self.ejecutar(instrucciones)?;
        match self.formato {
            FormatoSalida::Texto => Ok(Respuesta {
                texto,
                uso: Uso {
                    tokens_entrada: 0,
                    tokens_salida: 0,
                    costo_usd: None,
                },
            }),
            FormatoSalida::ClaudeJson => parsear_claude_con_stderr(&texto, stderr_indisponible),
        }
    }

    fn borrar_llamadas_huerfanas(&self) -> Result<usize> {
        borrar_subcarpetas_de_llamada(&self.carpeta_trabajo)
    }
}

pub struct ProveedorFijo {
    respuestas: Mutex<std::collections::VecDeque<std::result::Result<String, String>>>,
    recibido: Mutex<Vec<String>>,
}

impl ProveedorFijo {
    pub fn nuevo(respuestas: Vec<std::result::Result<String, String>>) -> ProveedorFijo {
        Self {
            respuestas: Mutex::new(respuestas.into()),
            recibido: Mutex::new(Vec::new()),
        }
    }

    pub fn recibido(&self) -> Vec<String> {
        self.recibido
            .lock()
            .map(|recibido| recibido.clone())
            .unwrap_or_default()
    }
}

impl Proveedor for ProveedorFijo {
    fn nombre(&self) -> String {
        "fijo".into()
    }

    fn completar(&self, instrucciones: &str) -> Result<Respuesta> {
        self.recibido
            .lock()
            .map_err(|_| anyhow!("se interrumpió el registro del proveedor fijo"))?
            .push(instrucciones.to_owned());
        let respuesta = self
            .respuestas
            .lock()
            .map_err(|_| anyhow!("se interrumpió el proveedor fijo"))?
            .pop_front()
            .ok_or_else(|| anyhow!("el proveedor fijo no tiene más respuestas"))?;
        let texto = respuesta.map_err(|error| anyhow!("{error}"))?;
        Ok(Respuesta {
            texto,
            uso: Uso {
                tokens_entrada: 10,
                tokens_salida: 5,
                costo_usd: None,
            },
        })
    }
}

pub fn parsear_claude_json(s: &str) -> Result<Respuesta> {
    parsear_claude_con_stderr(s, false)
}

fn parsear_claude_con_stderr(s: &str, stderr_indisponible: bool) -> Result<Respuesta> {
    let json: Value = serde_json::from_str(s).context("interpretar la respuesta JSON de Claude")?;
    if json.get("is_error").and_then(Value::as_bool) == Some(true) {
        let costo_usd = json
            .get("total_cost_usd")
            .and_then(Value::as_f64)
            .or_else(|| {
                json.get("usage")
                    .and_then(|uso| uso.get("total_cost_usd"))
                    .and_then(Value::as_f64)
            });
        let uso = json.get("usage").filter(|uso| uso.is_object()).map(|uso| Uso {
            tokens_entrada: uso.get("input_tokens").and_then(Value::as_u64).unwrap_or(0)
                .saturating_add(
                    uso.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0),
                )
                .saturating_add(
                    uso.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0),
                ),
            tokens_salida: uso.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
            costo_usd,
        })
        .or_else(|| costo_usd.map(|costo_usd| Uso {
            tokens_entrada: 0,
            tokens_salida: 0,
            costo_usd: Some(costo_usd),
        }));
        let error = ErrorClaude {
            mensaje: json.get("result").and_then(Value::as_str).unwrap_or("sin detalle").to_owned(),
            uso,
        };
        if stderr_indisponible || senal_de_disponibilidad(&error.mensaje) {
            bail!(ErrorDisponibilidad::Claude(error));
        }
        bail!(error);
    }
    let texto = json
        .get("result")
        .and_then(Value::as_str)
        .context("la respuesta de Claude no contiene result")?
        .to_owned();
    let uso = json.get("usage").context("la respuesta de Claude no contiene usage")?;
    let mut tokens_entrada = uso
        .get("input_tokens")
        .and_then(Value::as_u64)
        .context("usage.input_tokens inválido")?;
    for campo in ["cache_creation_input_tokens", "cache_read_input_tokens"] {
        if let Some(valor) = uso.get(campo).filter(|valor| !valor.is_null()) {
            let tokens = valor.as_u64().with_context(|| format!("usage.{campo} inválido"))?;
            tokens_entrada = tokens_entrada.saturating_add(tokens);
        }
    }
    let tokens_salida = uso
        .get("output_tokens")
        .and_then(Value::as_u64)
        .context("usage.output_tokens inválido")?;
    let costo_usd = json
        .get("total_cost_usd")
        .and_then(Value::as_f64)
        .or_else(|| uso.get("total_cost_usd").and_then(Value::as_f64));
    Ok(Respuesta {
        texto,
        uso: Uso {
            tokens_entrada,
            tokens_salida,
            costo_usd,
        },
    })
}

fn ultimas_lineas(texto: &str, cantidad: usize) -> String {
    let lineas: Vec<_> = texto.lines().collect();
    lineas
        .iter()
        .rev()
        .take(cantidad)
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}

fn hogar_usuario() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

#[cfg(test)]
mod pruebas {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn un_hilo_que_no_responde_se_abandona_al_vencer_el_plazo() {
        // El hilo duerme más que el plazo, como uno que espera un pipe que un nieto no cierra.
        let receptor = en_hilo(|| thread::sleep(Duration::from_secs(3)));
        let inicio = Instant::now();

        let error = recibir(&receptor, Instant::now() + Duration::from_millis(100), "stdout")
            .unwrap_err()
            .to_string();

        assert!(inicio.elapsed() < Duration::from_secs(2));
        assert!(error.contains("stdout") && error.contains("se abandonó"), "{error}");
    }

    #[test]
    fn un_hilo_que_responde_a_tiempo_entrega_su_resultado() {
        let receptor = en_hilo(|| 7);

        assert_eq!(recibir(&receptor, Instant::now() + PLAZO_LECTORES, "stdout").unwrap(), 7);
    }

    #[test]
    fn r9_codigos_http_y_dns_necesitan_contexto() {
        let casos = [
            ("429", false),
            ("529", false),
            ("DNS", false),
            ("getaddrinfo", true),
            ("EAI_AGAIN", true),
            ("ENOTFOUND", true),
            ("HTTP 429", true),
            ("status 529", true),
            ("status: 429", true),
            ("code 529", true),
            ("code: 429", true),
            ("error 529", true),
            ("429 Too Many Requests", true),
            ("529 Service Overloaded", true),
            ("usage limit reached", true),
            ("The request to Claude timed out", true),
        ];
        let discrepancias: Vec<_> = casos
            .into_iter()
            .filter(|(mensaje, esperado)| senal_de_disponibilidad(mensaje) != *esperado)
            .collect();
        assert!(discrepancias.is_empty(), "{discrepancias:?}");
    }

    #[test]
    fn borra_solo_las_subcarpetas_de_llamada_con_pid_y_numero() {
        let temporal = tempfile::tempdir().unwrap();
        let carpeta = temporal.path();
        for nombre in ["llamada-123-4", "llamada-999-0"] {
            fs::create_dir_all(carpeta.join(nombre).join("sub")).unwrap();
            fs::write(carpeta.join(nombre).join("resto.txt"), "quedó de una llamada").unwrap();
        }
        fs::create_dir(carpeta.join("llamada-abc-1")).unwrap();
        fs::create_dir(carpeta.join("llamada-123")).unwrap();
        fs::create_dir(carpeta.join("otra-carpeta")).unwrap();
        fs::write(carpeta.join("llamada-5-5"), "un archivo, no una subcarpeta").unwrap();
        let proveedor = ProveedorComando {
            programa: "cmd".into(),
            argumentos: Vec::new(),
            entorno: Vec::new(),
            carpeta_trabajo: carpeta.to_path_buf(),
            formato: FormatoSalida::Texto,
            limite_seg: 5,
        };

        assert_eq!(proveedor.borrar_llamadas_huerfanas().unwrap(), 2);

        assert!(!carpeta.join("llamada-123-4").exists());
        assert!(!carpeta.join("llamada-999-0").exists());
        assert!(carpeta.join("llamada-abc-1").is_dir());
        assert!(carpeta.join("llamada-123").is_dir());
        assert!(carpeta.join("otra-carpeta").is_dir());
        assert!(carpeta.join("llamada-5-5").is_file());

        // Sin carpeta de trabajo todavía no hay nada que borrar ni es un error.
        let proveedor = ProveedorComando {
            carpeta_trabajo: carpeta.join("no-existe"),
            ..proveedor
        };
        assert_eq!(proveedor.borrar_llamadas_huerfanas().unwrap(), 0);
    }

    #[test]
    fn la_lectura_guarda_hasta_el_tope_y_cuenta_lo_descartado() {
        let lectura = leer_con_tope(Cursor::new(vec![b'x'; 100]), 10).unwrap();

        assert_eq!(lectura.bytes, vec![b'x'; 10]);
        assert_eq!(lectura.descartados, 90);
        let completa = leer_con_tope(Cursor::new(vec![b'x'; 10]), 10).unwrap();
        assert_eq!(completa.bytes.len(), 10);
        assert_eq!(completa.descartados, 0);
    }
}
