pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod opencode;

pub use antigravity::{LectorAntigravity, espacio_de_trabajo};
pub use claude_code::{LectorClaudeCode, codificar_carpeta_claude};
pub use codex::{LectorCodex, cwd_de_sesion_codex};
pub use opencode::LectorOpenCode;

/// Las herramientas de las copias, con la cadena con que cada lector las guarda.
pub const HERRAMIENTAS: [&str; 4] = [
    claude_code::HERRAMIENTA,
    codex::HERRAMIENTA,
    opencode::HERRAMIENTA,
    antigravity::HERRAMIENTA,
];

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, DirEntry, File};
use std::io::{self, BufRead, BufReader, Read, Write as _};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use regex::{Regex, RegexSet};
use rusqlite::{Connection, OpenFlags};
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::documento;
use crate::indice::{DocIndexado, TipoDoc};
use crate::secretos::{Filtro, recortar};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rol {
    Usuario,
    Asistente,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mensaje {
    pub n: usize,
    pub rol: Rol,
    pub fecha: DateTime<Utc>,
    pub texto: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edicion {
    pub ruta: String,
    pub n_mensaje: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractoPrueba {
    pub comando: String,
    pub extracto: String,
    pub n_mensaje: usize,
    #[serde(default)]
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub entrada: u64,
    pub salida: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversacion {
    pub herramienta: String,
    pub sesion: String,
    pub cwd: String,
    pub rama: Option<String>,
    pub modelo: Option<String>,
    pub inicio: DateTime<Utc>,
    pub fin: DateTime<Utc>,
    pub mensajes: Vec<Mensaje>,
    pub ediciones: Vec<Edicion>,
    pub pruebas: Vec<ExtractoPrueba>,
    pub tokens: Option<Tokens>,
    pub reconocidos: BTreeMap<String, u64>,
    pub no_reconocidos: BTreeMap<String, u64>,
}

pub trait Lector: Send + Sync {
    fn herramienta(&self) -> &'static str;
    fn candidatos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>>;
    /// Todos los archivos de las ubicaciones, sin el límite de antigüedad de `candidatos`.
    fn candidatos_historicos(&self, ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        self.candidatos(ubicaciones)
    }
    /// Firma con que el vigilante reconoce que un candidato no cambió: fecha de modificación en
    /// nanosegundos y tamaño. `None` si el candidato no existe o no es un archivo.
    fn firma(&self, candidato: &Path) -> Result<Option<(i64, i64)>> {
        firma_de_archivo(candidato)
    }
    fn leer(&self, archivo: &Path, pruebas: &RegexSet) -> Result<Option<Conversacion>>;
}

/// Fecha de modificación (ns desde la época) y tamaño de un archivo. Devuelve `None` si la ruta
/// no existe, es un enlace o no es un archivo: los enlaces no se siguen.
pub fn firma_de_archivo(ruta: &Path) -> Result<Option<(i64, i64)>> {
    let metadata = match fs::symlink_metadata(ruta) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("consultar {}", ruta.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(None);
    }
    let modificado = metadata.modified().context("leer fecha de modificación")?;
    let nanos = modificado
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let nanos = i64::try_from(nanos).unwrap_or(i64::MAX);
    let tamano = i64::try_from(metadata.len()).map_err(|_| anyhow!("tamaño de archivo fuera de rango"))?;
    Ok(Some((nanos, tamano)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncabezadoCopia {
    pub herramienta: String,
    pub sesion: String,
    pub proyecto: String,
    pub cwd: String,
    pub rama: Option<String>,
    pub modelo: Option<String>,
    pub inicio: DateTime<Utc>,
    pub fin: DateTime<Utc>,
    pub ediciones: Vec<Edicion>,
    pub pruebas: Vec<ExtractoPrueba>,
    pub tokens: Option<Tokens>,
    #[serde(default)]
    pub reconocidos: BTreeMap<String, u64>,
    #[serde(default)]
    pub no_reconocidos: BTreeMap<String, u64>,
}

pub fn guardar_copia(
    c: &Conversacion,
    proyecto: &str,
    filtro: &Filtro,
    dir: &Path,
) -> Result<(PathBuf, DocIndexado)> {
    for componente in [&c.herramienta, &c.sesion] {
        validar_componente(componente)?;
        ensure!(
            filtro.filtrar(componente).eliminados.is_empty(),
            "identificador de copia sensible"
        );
    }
    let filtrar = |texto: &str| filtro.filtrar(texto).texto;
    let enc = EncabezadoCopia {
        herramienta: c.herramienta.clone(),
        sesion: c.sesion.clone(),
        proyecto: filtrar(proyecto),
        cwd: filtrar(&c.cwd),
        rama: c.rama.as_deref().map(filtrar),
        modelo: c.modelo.as_deref().map(filtrar),
        inicio: c.inicio,
        fin: c.fin,
        ediciones: c
            .ediciones
            .iter()
            .map(|edicion| Edicion {
                ruta: filtrar(&edicion.ruta),
                n_mensaje: edicion.n_mensaje,
            })
            .collect(),
        pruebas: c
            .pruebas
            .iter()
            .map(|prueba| ExtractoPrueba {
                comando: filtrar_comando(filtro, &prueba.comando),
                extracto: cola_de_salida(&filtrar(&prueba.extracto)),
                n_mensaje: prueba.n_mensaje,
                exit_code: prueba.exit_code,
            })
            .collect(),
        tokens: c.tokens.clone(),
        reconocidos: filtrar_contadores(filtro, &c.reconocidos),
        no_reconocidos: filtrar_contadores(filtro, &c.no_reconocidos),
    };

    let mut cuerpo = String::new();
    for mensaje in &c.mensajes {
        let rol = match mensaje.rol {
            Rol::Usuario => "usuario",
            Rol::Asistente => "asistente",
        };
        writeln!(
            cuerpo,
            "### m{} · {rol} · {}\n",
            mensaje.n,
            fecha_utc(mensaje.fecha)
        )?;
        let texto = recortar(&filtrar(&mensaje.texto), 4000);
        for linea in texto.split_inclusive('\n') {
            if numero_de_ancla(linea).is_some() {
                // Un encabezado citado en un mensaje no debe crear una referencia.
                cuerpo.push_str(r"\#\#\#");
                cuerpo.push_str(&linea[3..]);
            } else {
                cuerpo.push_str(linea);
            }
        }
        cuerpo.push_str("\n\n");
    }

    let relativa = format!("{}/{}.md", enc.herramienta, enc.sesion);
    let ruta = dir.join(&relativa);
    let carpeta = dir.join(&enc.herramienta);
    let copia = documento::serializar(&enc, &cuerpo)?;
    fs::create_dir_all(&carpeta).context("crear carpeta de copias")?;
    escribir_copia(&carpeta, &ruta, &copia)?;
    let doc = doc_de_copia(&enc, &cuerpo);
    Ok((ruta, doc))
}

/// Reconstruye el documento indexable a partir de una copia guardada.
pub fn doc_de_copia(enc: &EncabezadoCopia, cuerpo: &str) -> DocIndexado {
    DocIndexado {
        id: format!("conv:{}:{}", enc.herramienta, enc.sesion),
        proyecto: enc.proyecto.clone(),
        tipo: TipoDoc::Conversacion,
        titulo: format!("{} · {}", enc.herramienta, enc.sesion),
        cuerpo: cuerpo.to_owned(),
        ruta: format!("{}/{}.md", enc.herramienta, enc.sesion),
        fecha: fecha_utc(enc.fin),
        agente: Some(enc.herramienta.clone()),
    }
}

pub fn leer_copia(ruta: &Path) -> Result<(EncabezadoCopia, String)> {
    let texto =
        fs::read_to_string(ruta).with_context(|| format!("leer copia {}", ruta.display()))?;
    documento::parsear(&texto).with_context(|| format!("parsear copia {}", ruta.display()))
}

pub fn listar_copias(dir: &Path, herramienta: &str) -> Result<Vec<(PathBuf, EncabezadoCopia)>> {
    validar_componente(herramienta)?;
    let mut copias = Vec::new();
    for ruta in archivos_con_extension(&dir.join(herramienta), "md")? {
        match leer_copia(&ruta) {
            Ok((enc, _)) => copias.push((ruta, enc)),
            Err(error) => {
                tracing::warn!(ruta = %ruta.display(), %error, "Se omitió una copia ilegible");
            }
        }
    }
    Ok(copias)
}

pub fn mensajes_de_copia(cuerpo: &str, n: usize, vecinos: usize) -> Option<String> {
    let anclas = anclas_de_copia(cuerpo);
    let indice = anclas.iter().position(|&(numero, _, _, _)| numero == n)?;
    let inicio = anclas[indice.saturating_sub(vecinos)].2;
    let siguiente = indice.saturating_add(vecinos).saturating_add(1);
    let fin = anclas
        .get(siguiente)
        .map_or(cuerpo.len(), |&(_, _, inicio, _)| inicio);
    Some(cuerpo[inicio..fin].trim_end().to_owned())
}

/// Anclas `(n, fecha, inicio_byte, fin_byte)` de los mensajes guardados en una copia.
pub(crate) fn anclas_de_copia(cuerpo: &str) -> Vec<(usize, DateTime<Utc>, usize, usize)> {
    let mut inicio = 0;
    let mut cabeceras = Vec::new();
    for linea in cuerpo.split_inclusive('\n') {
        if let Some((numero, fecha)) = cabecera_de_ancla(linea) {
            cabeceras.push((numero, fecha, inicio));
        }
        inicio += linea.len();
    }
    cabeceras
        .iter()
        .enumerate()
        .map(|(i, &(numero, fecha, ini))| {
            let fin = cabeceras
                .get(i + 1)
                .map_or(cuerpo.len(), |&(_, _, sig)| sig);
            (numero, fecha, ini, fin)
        })
        .collect()
}

/// Número `n` de una línea `### m<n> · <rol> · <fecha>` de una copia. Exige el rol y una fecha
/// RFC 3339 válidos: un encabezado citado en un mensaje no debe contar como ancla.
pub(crate) fn numero_de_ancla(linea: &str) -> Option<usize> {
    cabecera_de_ancla(linea).map(|(numero, _)| numero)
}

fn cabecera_de_ancla(linea: &str) -> Option<(usize, DateTime<Utc>)> {
    let linea = linea.trim_end_matches(['\r', '\n']).strip_prefix("### m")?;
    let (numero, resto) = linea.split_once(" · ")?;
    let (rol, fecha) = resto.split_once(" · ")?;
    if matches!(rol, "usuario" | "asistente")
        && let Ok(fecha) = DateTime::parse_from_rfc3339(fecha)
    {
        return Some((numero.parse().ok()?, fecha.to_utc()));
    }
    None
}

fn fecha_utc(fecha: DateTime<Utc>) -> String {
    fecha.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn validar_componente(nombre: &str) -> Result<()> {
    ensure!(
        !nombre.is_empty()
            && !nombre.ends_with([' ', '.'])
            && !nombre.contains(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c)),
        "componente inválido en la ruta de la copia"
    );
    Ok(())
}

fn escribir_copia(carpeta: &Path, destino: &Path, copia: &str) -> Result<()> {
    let (temporal, mut archivo) = loop {
        let ruta = carpeta.join(format!(".copia-{:016x}.tmp", fastrand::u64(..)));
        match File::options().write(true).create_new(true).open(&ruta) {
            Ok(archivo) => break (ruta, archivo),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("crear el archivo temporal de la copia"),
        }
    };
    let escritura = archivo.write_all(copia.as_bytes());
    drop(archivo);
    let resultado = escritura.and_then(|()| fs::rename(&temporal, destino));
    if resultado.is_err() {
        let _ = fs::remove_file(temporal);
    }
    resultado.context("publicar la copia de conversación")
}

fn entradas(dir: &Path) -> Result<impl Iterator<Item = io::Result<DirEntry>>> {
    let contenido = match fs::read_dir(dir) {
        Ok(contenido) => Some(contenido),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("leer carpeta {}", dir.display())),
    };
    Ok(contenido.into_iter().flatten())
}

fn archivos_con_extension(dir: &Path, extension: &str) -> Result<Vec<PathBuf>> {
    let mut archivos = Vec::new();
    for entrada in entradas(dir)? {
        let entrada = entrada?;
        let ruta = entrada.path();
        if ruta.extension().is_some_and(|ext| ext == extension) && entrada.file_type()?.is_file() {
            archivos.push(ruta);
        }
    }
    archivos.sort();
    Ok(archivos)
}

/// Conexión SQLite de solo lectura lógica. Si la base de origen tiene un `-wal` con datos sin
/// consolidar, copia `.db` y `-wal` a una carpeta temporal efímera para reproducir el WAL sin
/// escribir ni bloquear la carpeta original; de lo contrario abre con `mode=ro&immutable=1`.
///
/// El orden de campos es intencional: `conexion` se cierra antes de borrar `_temporal` en Windows.
pub(super) struct BaseLectura {
    conexion: Connection,
    _temporal: Option<CarpetaBaseTemporal>,
}

impl Deref for BaseLectura {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.conexion
    }
}

struct CarpetaBaseTemporal(PathBuf);

impl Drop for CarpetaBaseTemporal {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn abrir_base(base: &Path, herramienta: &str) -> Result<BaseLectura> {
    let wal = PathBuf::from(format!("{}-wal", base.display()));
    let tiene_wal = fs::metadata(&wal).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0);
    if !tiene_wal {
        return abrir_base_inmutable(base, herramienta);
    }
    match abrir_copia_wal(base, &wal, herramienta) {
        Ok(lectura) => Ok(lectura),
        Err(_) => match abrir_copia_wal(base, &wal, herramienta) {
            Ok(lectura) => Ok(lectura),
            Err(_) => abrir_base_inmutable(base, herramienta),
        },
    }
}

fn abrir_copia_wal(base: &Path, wal: &Path, herramienta: &str) -> Result<BaseLectura> {
    let carpeta = loop {
        let ruta = std::env::temp_dir().join(format!(
            "alejandria-sqlite-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        match fs::create_dir(&ruta) {
            Ok(()) => break CarpetaBaseTemporal(ruta),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("crear carpeta temporal para leer la base de {herramienta}")
                });
            }
        }
    };
    let copia_db = carpeta.0.join("copia.db");
    let copia_wal = carpeta.0.join("copia.db-wal");
    fs::copy(base, &copia_db)
        .with_context(|| format!("copiar la base de {herramienta} {}", base.display()))?;
    // Si otro proceso truncó o borró el WAL entre la comprobación y la copia, seguimos con la DB.
    let _ = fs::copy(wal, &copia_wal);
    let conexion = Connection::open_with_flags(
        &copia_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("abrir la copia WAL de {herramienta} {}", base.display()))?;
    conexion.busy_timeout(Duration::from_millis(500))?;
    conexion
        .query_row("PRAGMA schema_version", [], |_| Ok(()))
        .with_context(|| format!("validar la copia WAL de {herramienta} {}", base.display()))?;
    Ok(BaseLectura {
        conexion,
        _temporal: Some(carpeta),
    })
}

fn abrir_base_inmutable(base: &Path, herramienta: &str) -> Result<BaseLectura> {
    let mut uri = String::from("file:///");
    for caracter in base.to_string_lossy().replace('\\', "/").chars() {
        match caracter {
            '%' => uri.push_str("%25"),
            ' ' => uri.push_str("%20"),
            '?' => uri.push_str("%3F"),
            '#' => uri.push_str("%23"),
            otro => uri.push(otro),
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    let conexion = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("abrir la base de {herramienta} {}", base.display()))?;
    Ok(BaseLectura {
        conexion,
        _temporal: None,
    })
}

/// Abre un archivo de líneas. Si el nombre termina en `.zst`, lo decodifica en streaming (todos
/// los marcos concatenados); si no, lo lee tal cual.
pub fn abrir_lineas(archivo: &Path) -> Result<Box<dyn BufRead>> {
    let origen = File::open(archivo).with_context(|| format!("abrir {}", archivo.display()))?;
    let origen = BufReader::new(origen);
    let comprimido = archivo
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zst"));
    if !comprimido {
        return Ok(Box::new(origen));
    }
    let lector = LectorZst::nuevo(origen)
        .with_context(|| format!("decodificar {}", archivo.display()))?;
    Ok(Box::new(BufReader::new(lector)))
}

type Marco = StreamingDecoder<BufReader<File>, FrameDecoder>;

/// Flujo de un archivo zstd con uno o varios marcos concatenados. `StreamingDecoder` lee un solo
/// marco: al terminarlo se recupera el lector interno y, si quedan bytes, se abre el siguiente.
struct LectorZst {
    marco: Option<Marco>,
}

impl LectorZst {
    fn nuevo(origen: BufReader<File>) -> io::Result<Self> {
        Ok(Self {
            marco: Some(Marco::new(origen).map_err(io::Error::other)?),
        })
    }
}

impl Read for LectorZst {
    fn read(&mut self, destino: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some(marco) = self.marco.as_mut() else {
                return Ok(0);
            };
            let leidos = marco.read(destino)?;
            if leidos > 0 || destino.is_empty() {
                return Ok(leidos);
            }
            // El marco terminó. Un EOF limpio en su borde cierra el flujo; lo que siga debe ser
            // el encabezado de otro marco válido, o es un error.
            if marco.get_mut().fill_buf()?.is_empty() {
                self.marco = None;
                return Ok(0);
            }
            if let Some(terminado) = self.marco.take() {
                self.marco = Some(Marco::new(terminado.into_inner()).map_err(io::Error::other)?);
            }
        }
    }
}

fn leer_lineas(archivo: &Path, mut procesar: impl FnMut(Value)) -> Result<()> {
    let mut lector = abrir_lineas(archivo)?;
    let mut linea = Vec::new();
    while lector
        .read_until(b'\n', &mut linea)
        .with_context(|| format!("leer {}", archivo.display()))?
        > 0
    {
        if let Ok(valor) = serde_json::from_slice(&linea) {
            procesar(valor);
        }
        linea.clear();
    }
    Ok(())
}

fn bloques(contenido: &Value) -> impl Iterator<Item = &Value> {
    contenido.as_array().into_iter().flatten()
}

fn fragmentos_texto<'a>(contenido: &'a Value, tipos: &[&str]) -> impl Iterator<Item = &'a str> {
    let lista = contenido.as_array();
    let valores = lista.map_or_else(|| std::slice::from_ref(contenido), Vec::as_slice);
    valores.iter().filter_map(move |bloque| {
        if lista.is_some() && !bloque["type"].as_str().is_some_and(|tipo| tipos.contains(&tipo)) {
            return None;
        }
        bloque.as_str().or_else(|| bloque["text"].as_str())
    })
}

fn textos(contenido: &Value, tipos: &[&str]) -> String {
    fragmentos_texto(contenido, tipos)
        .collect::<Vec<_>>()
        .join("\n")
}

fn cola_de_salida(texto: &str) -> String {
    let texto = texto.trim_end_matches(['\r', '\n']);
    let inicio = texto
        .match_indices('\n')
        .rev()
        .nth(14)
        .map_or(0, |(salto, _)| salto + 1);
    let cola = &texto[inicio..];
    let inicio = cola.char_indices().rev().nth(1199).map_or(0, |(i, _)| i);
    cola[inicio..].to_owned()
}

fn fecha_de(linea: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(linea["timestamp"].as_str()?)
        .ok()
        .map(|fecha| fecha.to_utc())
}

fn tokens_de(uso: &Value) -> Option<Tokens> {
    let entrada = uso["input_tokens"].as_u64();
    let salida = uso["output_tokens"].as_u64();
    (entrada.is_some() || salida.is_some()).then(|| Tokens {
        entrada: entrada.unwrap_or_default(),
        salida: salida.unwrap_or_default(),
    })
}

fn filtrar_comando(filtro: &Filtro, comando: &str) -> String {
    filtro.filtrar(comando).texto.chars().take(300).collect()
}

/// Verbos que leen, buscan o muestran texto. Un segmento que empieza con uno de ellos
/// puede nombrar una prueba (`grep "cargo test"`, `Remove-Item .pytest_cache`) sin ejecutarla.
const VERBOS_DE_LECTURA: &[&str] = &[
    "cat",
    "type",
    "head",
    "tail",
    "less",
    "more",
    "grep",
    "egrep",
    "rg",
    "findstr",
    "sed",
    "awk",
    "find",
    "ls",
    "dir",
    "echo",
    "printf",
    "git",
    "wc",
    "diff",
    "select-string",
    "sls",
    "get-content",
    "gc",
    "get-childitem",
    "gci",
    "get-item",
    "test-path",
    "write-host",
    "write-output",
    "remove-item",
    "rm",
    "del",
    "cp",
    "mv",
    "copy-item",
    "move-item",
    "set-content",
    "out-file",
];

/// Cuántos tokens de la cabeza de un segmento se comparan con los patrones de prueba.
const TOKENS_DE_CABEZA: usize = 6;

/// Apertura de un heredoc de shell: `<<EOF`, `<<'EOF'`, `<<"EOF"`, `<<-EOF`. El delimitador
/// sin comillas empieza con letra para no confundir un desplazamiento (`1 << 2`) con un heredoc.
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|[^<])<<-?[ \t]*(?:'([^'\r\n]+)'|"([^"\r\n]+)"|\\?([A-Za-z_]\w*))"#)
        .expect("regex de heredoc válida")
});

/// Decide si un comando ejecuta una prueba y no solo la nombra.
///
/// Buscar el patrón en todo el texto contaba como prueba cualquier comando de lectura que
/// mencionara `.pytest_cache`, o el cuerpo de un heredoc que citaba `cargo test`. Se quitan
/// los cuerpos, se separa en segmentos y solo se comparan los primeros tokens de cada uno,
/// que es donde está el programa que se ejecuta.
pub fn es_prueba(comando: &str, pruebas: &RegexSet) -> bool {
    let limpio = sin_cuerpos_de_heredoc(comando);
    dividir_segmentos_comando(&limpio)
        .into_iter()
        .any(|segmento| segmento_es_prueba(&segmento, pruebas))
}

/// Divide un comando en segmentos (`\n`, `;`, `|`, `&&`, `||`) respetando comillas simples,
/// comillas dobles y escapes fuera de comillas simples.
fn dividir_segmentos_comando(comando: &str) -> Vec<String> {
    let mut segmentos = Vec::new();
    let mut actual = String::new();
    let mut comilla: Option<char> = None;
    let mut chars = comando.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = comilla {
            actual.push(c);
            if c == q {
                comilla = None;
            } else if c == '\\' && q == '"' && let Some(siguiente) = chars.next() {
                actual.push(siguiente);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                comilla = Some(c);
                actual.push(c);
            }
            '\\' => {
                actual.push(c);
                if matches!(chars.peek(), Some(';' | '|' | '&' | '\'' | '"' | '\n')) {
                    if let Some(siguiente) = chars.next() {
                        actual.push(siguiente);
                    }
                }
            }
            '\n' | ';' => {
                segmentos.push(std::mem::take(&mut actual));
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                segmentos.push(std::mem::take(&mut actual));
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                segmentos.push(std::mem::take(&mut actual));
            }
            otro => actual.push(otro),
        }
    }
    if !actual.is_empty() {
        segmentos.push(actual);
    }
    segmentos
}

/// Divide un segmento de shell en tokens respetando comillas para conservar rutas con espacios.
fn dividir_tokens_shell(segmento: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut actual = String::new();
    let mut en_token = false;
    let mut comilla: Option<char> = None;
    let mut chars = segmento.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = comilla {
            if c == q {
                comilla = None;
            } else if c == '\\' && q == '"' && matches!(chars.peek(), Some('"' | '\\')) {
                if let Some(siguiente) = chars.next() {
                    actual.push(siguiente);
                }
            } else {
                actual.push(c);
            }
            en_token = true;
            continue;
        }
        match c {
            '\'' | '"' => {
                comilla = Some(c);
                en_token = true;
            }
            c if c.is_whitespace() => {
                if en_token {
                    tokens.push(std::mem::take(&mut actual));
                    en_token = false;
                }
            }
            otro => {
                actual.push(otro);
                en_token = true;
            }
        }
    }
    if en_token {
        tokens.push(actual);
    }
    tokens
}

/// Quita el contenido de heredocs de shell y de here-strings de PowerShell, que es texto
/// para otro programa y no un comando. La línea que los abre se conserva.
fn sin_cuerpos_de_heredoc(comando: &str) -> String {
    let mut limpio = String::with_capacity(comando.len());
    // Un heredoc puede declarar varios delimitadores en la misma línea; se cierran en orden.
    let mut delimitadores: VecDeque<String> = VecDeque::new();
    let mut cierre_de_cadena: Option<&str> = None;
    for linea in comando.lines() {
        if let Some(cierre) = cierre_de_cadena {
            // El cierre de un here-string puede traer más comandos tras `'@`.
            if let Some(resto) = linea.trim_start().strip_prefix(cierre) {
                cierre_de_cadena = None;
                limpio.push_str(resto);
                limpio.push('\n');
            }
            continue;
        }
        if let Some(delimitador) = delimitadores.front() {
            if linea.trim() == delimitador.as_str() {
                delimitadores.pop_front();
            }
            continue;
        }
        for apertura in HEREDOC.captures_iter(linea) {
            if let Some(delimitador) = (1..=3).find_map(|grupo| apertura.get(grupo)) {
                delimitadores.push_back(delimitador.as_str().to_owned());
            }
        }
        let fin = linea.trim_end();
        if fin.ends_with("@'") {
            cierre_de_cadena = Some("'@");
        } else if fin.ends_with("@\"") {
            cierre_de_cadena = Some("\"@");
        }
        limpio.push_str(linea);
        limpio.push('\n');
    }
    limpio
}

fn segmento_es_prueba(segmento: &str, pruebas: &RegexSet) -> bool {
    let tokens = dividir_tokens_shell(segmento);
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    // Variables de entorno y envoltorios que preceden al programa real.
    let mut inicio = 0;
    while let Some(&token) = tokens.get(inicio) {
        let envoltorio = ["&", ".", "call", "env", "time"]
            .iter()
            .any(|prefijo| token.eq_ignore_ascii_case(prefijo));
        if envoltorio || es_asignacion(token) {
            inicio += 1;
        } else if token.eq_ignore_ascii_case("timeout")
            && tokens.get(inicio + 1).is_some_and(|plazo| es_plazo(plazo))
        {
            inicio += 2;
        } else {
            break;
        }
    }
    let tokens = &tokens[inicio..];
    let Some((&primero, resto)) = tokens.split_first() else {
        return false;
    };
    let verbo = nombre_ejecutable(primero).to_lowercase();
    if VERBOS_DE_LECTURA.contains(&verbo.as_str()) {
        return false;
    }
    // Si el ejecutable tiene ruta o extensión Windows (`cargo.exe`, `C:\...\npm.cmd`), se
    // normaliza a su nombre base en la posición de comando, mientras los argumentos de ruta en
    // `resto` se filtran para no confundir rutas de archivos con pruebas.
    let ejecutable = nombre_ejecutable(primero);
    let cabeza = std::iter::once(ejecutable)
        .chain(
            resto
                .iter()
                .copied()
                .filter(|token| !es_ruta(token) && !token.contains('=')),
        )
        .take(TOKENS_DE_CABEZA)
        .collect::<Vec<_>>()
        .join(" ");
    let anclado = |i: usize| pruebas.patterns()[i].starts_with('^');
    if pruebas.matches(&cabeza).into_iter().any(|i| !anclado(i)) {
        return true;
    }
    // Los patrones anclados conservan la posición exacta de cada argumento.
    let cabeza_real = std::iter::once(ejecutable)
        .chain(resto.iter().copied())
        .take(TOKENS_DE_CABEZA)
        .collect::<Vec<_>>()
        .join(" ");
    pruebas.matches(&cabeza_real).into_iter().any(anclado)
}

fn nombre_ejecutable(token: &str) -> &str {
    let base = token
        .trim_matches(['(', '`', '"', '\''])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token);
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if base.len() > ext.len()
            && base[base.len() - ext.len()..].eq_ignore_ascii_case(ext)
        {
            return &base[..base.len() - ext.len()];
        }
    }
    base
}

fn es_ruta(token: &str) -> bool {
    let token = token.trim_matches(['"', '\'']);
    token.contains(['/', '\\']) || (token.starts_with('.') && token.chars().nth(1).is_some())
}

fn es_asignacion(token: &str) -> bool {
    token.split_once('=').is_some_and(|(nombre, _)| {
        nombre.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && nombre.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn es_plazo(token: &str) -> bool {
    let cifras = token.trim_end_matches(['s', 'm', 'h', 'd']);
    !cifras.is_empty() && cifras.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Un paso de una llamada, en el orden en que su resultado aparece en la salida.
enum Paso<'a> {
    Comando(&'a str),
    /// `write_stdin` sobre el proceso con ese `session_id`.
    Consulta(u64),
}

enum Posicion {
    /// Comando que no es prueba. Ocupa su lugar en las salidas, pero no se emite.
    Ignorada,
    Prueba {
        comando: String,
        orden: usize,
    },
    Consulta(u64),
}

struct PruebasPendientes {
    posiciones: Vec<Posicion>,
    n_mensaje: usize,
    /// El JS lanza las llamadas con `Promise.all` o `Promise.allSettled`: si faltan salidas,
    /// no se sabe de cuáles.
    en_paralelo: bool,
}

/// Prueba vista cuyo resultado final aún no llega. Guarda la salida acumulada hasta ahora.
struct PruebaAbierta {
    comando: String,
    texto: String,
    n_mensaje: usize,
    /// Orden en que se vio el comando, para emitir las que queden abiertas de forma estable.
    orden: usize,
}

impl PruebaAbierta {
    fn sin_salida(pendiente: PruebasPendientes) -> impl Iterator<Item = Self> {
        let n_mensaje = pendiente.n_mensaje;
        pendiente
            .posiciones
            .into_iter()
            .filter_map(move |posicion| match posicion {
                Posicion::Prueba { comando, orden } => Some(Self {
                    comando,
                    texto: String::new(),
                    n_mensaje,
                    orden,
                }),
                Posicion::Ignorada | Posicion::Consulta(_) => None,
            })
    }
}

/// Tope de la salida que se acumula de un proceso en marcha. Solo se muestra la cola.
const MAX_TEXTO_ACUMULADO: usize = 64 * 1024;

fn acumular(destino: &mut String, nuevo: &str) {
    destino.push_str(nuevo);
    if destino.len() > MAX_TEXTO_ACUMULADO {
        let mut corte = destino.len() - MAX_TEXTO_ACUMULADO;
        while !destino.is_char_boundary(corte) {
            corte += 1;
        }
        destino.drain(..corte);
    }
}

#[derive(Default)]
struct SalidaPrueba {
    texto: String,
    exit_code: Option<i64>,
    /// Presente mientras el proceso sigue corriendo: permite consultarlo después.
    session_id: Option<u64>,
}

/// Lo que devuelve una llamada: resultados o una celda que cedió el turno sin terminar.
enum Respuesta {
    /// Una salida por paso, en el orden de la llamada. Vacío si hay un texto que no se puede
    /// repartir entre varios pasos.
    Resultados(Vec<SalidaPrueba>),
    Celda(u64),
}

struct Lectura {
    filtro: Filtro,
    mensajes: Vec<Mensaje>,
    ediciones: Vec<Edicion>,
    pruebas: Vec<ExtractoPrueba>,
    /// Llamadas que esperan su salida, por call_id.
    pendientes: HashMap<String, PruebasPendientes>,
    /// Llamadas cuya salida llegará por un `wait` de la celda, por número de celda.
    celdas: HashMap<u64, PruebasPendientes>,
    /// Pruebas cuyo proceso sigue corriendo, por `session_id`.
    procesos: HashMap<u64, PruebaAbierta>,
    comandos_vistos: usize,
}

impl Lectura {
    fn nueva() -> Self {
        Self {
            filtro: Filtro::nuevo(),
            mensajes: Vec::new(),
            ediciones: Vec::new(),
            pruebas: Vec::new(),
            pendientes: HashMap::new(),
            celdas: HashMap::new(),
            procesos: HashMap::new(),
            comandos_vistos: 0,
        }
    }

    fn mensaje(&mut self, rol: Rol, fecha: Option<DateTime<Utc>>, texto: &str) {
        if texto.is_empty() {
            return;
        }
        let fecha = fecha
            .or_else(|| self.mensajes.last().map(|m| m.fecha))
            .unwrap_or_default();
        self.mensajes.push(Mensaje {
            n: self.mensajes.len() + 1,
            rol,
            fecha,
            texto: recortar(&self.filtro.filtrar(texto).texto, 4000),
        });
    }

    fn edicion(&mut self, ruta: &str) {
        self.ediciones.push(Edicion {
            ruta: self.filtro.filtrar(ruta).texto,
            n_mensaje: self.mensajes.len().max(1),
        });
    }

    fn comando(&mut self, id: &str, comando: &str, pruebas: &RegexSet) {
        self.pasos(id, [Paso::Comando(comando)], false, pruebas);
    }

    fn pasos<'a>(
        &mut self,
        id: &str,
        pasos: impl IntoIterator<Item = Paso<'a>>,
        en_paralelo: bool,
        pruebas: &RegexSet,
    ) {
        let posiciones: Vec<_> = pasos
            .into_iter()
            .map(|paso| match paso {
                Paso::Comando(comando) if es_prueba(comando, pruebas) => {
                    self.comandos_vistos += 1;
                    Posicion::Prueba {
                        comando: filtrar_comando(&self.filtro, comando),
                        orden: self.comandos_vistos,
                    }
                }
                Paso::Comando(_) => Posicion::Ignorada,
                Paso::Consulta(sesion) => Posicion::Consulta(sesion),
            })
            .collect();
        // Una consulta se registra aunque no haya pruebas en la llamada: su salida puede
        // cerrar una prueba lanzada antes. Si el proceso no se conoce, se ignora al llegar.
        if posiciones.iter().any(|posicion| !matches!(posicion, Posicion::Ignorada)) {
            let pendiente = PruebasPendientes {
                posiciones,
                n_mensaje: self.mensajes.len().max(1),
                en_paralelo,
            };
            if let Some(previa) = self.pendientes.insert(id.to_owned(), pendiente) {
                self.abandonar(previa);
            }
        }
    }

    /// Un `wait` sobre la celda recoge los resultados que la llamada original no entregó:
    /// pasan a esperar el call_id del `wait`.
    fn retomar_celda(&mut self, celda: u64, id: &str) {
        if let Some(pendiente) = self.celdas.remove(&celda)
            && let Some(previa) = self.pendientes.insert(id.to_owned(), pendiente)
        {
            self.abandonar(previa);
        }
    }

    /// `extraer` recibe cuántos pasos tiene la llamada: un texto plano solo se puede atribuir
    /// cuando es uno.
    fn resultado(&mut self, id: &str, extraer: impl FnOnce(usize) -> Respuesta) {
        let Some(pendiente) = self.pendientes.remove(id) else {
            return;
        };
        match extraer(pendiente.posiciones.len()) {
            Respuesta::Celda(celda) => {
                if let Some(previa) = self.celdas.insert(celda, pendiente) {
                    self.abandonar(previa);
                }
            }
            Respuesta::Resultados(salidas) => self.atribuir(pendiente, salidas),
        }
    }

    fn atribuir(&mut self, pendiente: PruebasPendientes, mut salidas: Vec<SalidaPrueba>) {
        let PruebasPendientes { mut posiciones, n_mensaje, en_paralelo } = pendiente;
        if posiciones.len() == 1 && salidas.len() > 1 {
            let exit_code = salidas.iter().rev().find_map(|salida| salida.exit_code);
            let session_id = salidas.iter().rev().find_map(|salida| salida.session_id);
            let texto = salidas
                .into_iter()
                .map(|salida| salida.texto)
                .collect::<Vec<_>>()
                .join("\n");
            salidas = vec![SalidaPrueba {
                texto,
                exit_code,
                session_id: session_id.filter(|_| exit_code.is_none()),
            }];
        } else if !en_paralelo && !salidas.is_empty() && salidas.len() < posiciones.len() {
            // Las llamadas corrieron una tras otra y el JS salió antes de tiempo (`exit()` tras
            // un fallo): las salidas son de los primeros pasos. Los demás no llegaron a correr,
            // así que no se emiten, ni ahora ni al cerrar la lectura.
            posiciones.truncate(salidas.len());
        } else if posiciones.len() != salidas.len() {
            // Una salida sin posición inequívoca no permite atribuir un resultado.
            salidas.clear();
        }
        let mut salidas = salidas.into_iter();
        for posicion in posiciones {
            let salida = salidas.next().unwrap_or_default();
            match posicion {
                Posicion::Ignorada => {}
                Posicion::Consulta(sesion) => self.consultar(sesion, salida),
                Posicion::Prueba { comando, orden } => {
                    let abierta = PruebaAbierta {
                        comando,
                        texto: salida.texto,
                        n_mensaje,
                        orden,
                    };
                    match (salida.exit_code, salida.session_id) {
                        // Sin código de salida y con sesión, el proceso sigue corriendo.
                        (None, Some(sesion)) => {
                            if let Some(previa) = self.procesos.insert(sesion, abierta) {
                                self.cerrar(previa, None);
                            }
                        }
                        (exit_code, _) => self.cerrar(abierta, exit_code),
                    }
                }
            }
        }
    }

    pub(super) fn actualizar_proceso(&mut self, sesion: u64, salida: SalidaPrueba) {
        self.consultar(sesion, salida);
    }

    /// Suma la salida de una consulta a la prueba de ese proceso y la cierra si ya terminó.
    fn consultar(&mut self, sesion: u64, salida: SalidaPrueba) {
        let Some(mut abierta) = self.procesos.remove(&sesion) else {
            return;
        };
        acumular(&mut abierta.texto, &salida.texto);
        if salida.exit_code.is_some() {
            self.cerrar(abierta, salida.exit_code);
        } else {
            self.procesos.insert(sesion, abierta);
        }
    }

    /// El filtro de secretos se aplica al texto completo: un secreto partido entre dos
    /// trozos de salida solo se reconoce una vez unidos.
    fn cerrar(&mut self, abierta: PruebaAbierta, exit_code: Option<i64>) {
        let texto = self.filtro.filtrar(&abierta.texto).texto;
        self.pruebas.push(ExtractoPrueba {
            comando: abierta.comando,
            extracto: cola_de_salida(&texto),
            n_mensaje: abierta.n_mensaje,
            exit_code,
        });
    }

    fn abandonar(&mut self, pendiente: PruebasPendientes) {
        for abierta in PruebaAbierta::sin_salida(pendiente) {
            self.cerrar(abierta, None);
        }
    }

    /// Una prueba vista no se pierde: si su resultado nunca llegó, se emite con lo
    /// acumulado y sin código de salida.
    fn cerrar_pendientes(&mut self) {
        let esperando: Vec<_> = self
            .pendientes
            .drain()
            .map(|(_, pendiente)| pendiente)
            .chain(self.celdas.drain().map(|(_, pendiente)| pendiente))
            .collect();
        let mut abiertas: Vec<_> = esperando
            .into_iter()
            .flat_map(PruebaAbierta::sin_salida)
            .chain(self.procesos.drain().map(|(_, abierta)| abierta))
            .collect();
        abiertas.sort_by_key(|abierta| abierta.orden);
        for abierta in abiertas {
            self.cerrar(abierta, None);
        }
    }

    fn terminar(mut self, herramienta: &str, metadatos: Metadatos) -> Option<Conversacion> {
        let inicio = self.mensajes.first()?.fecha;
        let fin = self.mensajes.last()?.fecha;
        self.cerrar_pendientes();
        let filtrar = |texto: &str| self.filtro.filtrar(texto).texto;
        Some(Conversacion {
            herramienta: herramienta.to_owned(),
            sesion: metadatos.sesion,
            cwd: filtrar(metadatos.cwd.as_deref().unwrap_or_default()),
            rama: metadatos.rama.as_deref().map(filtrar),
            modelo: metadatos.modelo.as_deref().map(filtrar),
            inicio,
            fin,
            mensajes: self.mensajes,
            ediciones: self.ediciones,
            pruebas: self.pruebas,
            tokens: metadatos.tokens,
            reconocidos: metadatos.reconocidos,
            no_reconocidos: metadatos.no_reconocidos,
        })
    }
}

#[derive(Default)]
struct Metadatos {
    sesion: String,
    cwd: Option<String>,
    rama: Option<String>,
    modelo: Option<String>,
    tokens: Option<Tokens>,
    reconocidos: BTreeMap<String, u64>,
    no_reconocidos: BTreeMap<String, u64>,
}

impl Metadatos {
    pub(super) fn contar(&mut self, tipo: String, reconocido: bool) {
        let destino = if reconocido {
            &mut self.reconocidos
        } else {
            &mut self.no_reconocidos
        };
        *destino.entry(tipo).or_default() += 1;
    }
}

fn filtrar_contadores(filtro: &Filtro, contadores: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    let mut filtrados = BTreeMap::new();
    for (tipo, cantidad) in contadores {
        let tipo = filtro.filtrar(tipo).texto;
        *filtrados.entry(tipo).or_insert(0) += cantidad;
    }
    filtrados
}

/// El nombre del archivo sin `.zst` y sin `.jsonl`.
fn sesion_de_archivo(archivo: &Path) -> String {
    let nombre = archivo.file_name().unwrap_or_default().to_string_lossy();
    let nombre = nombre.strip_suffix(".zst").unwrap_or(&nombre);
    nombre.strip_suffix(".jsonl").unwrap_or(nombre).to_owned()
}
