//! Inventario de fuentes, recortes, deduplicación, material de cada fuente, lotes y estimación.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};

use super::{
    CARACTERES_POR_TOKEN, FACTOR_ENTRADA_ARMADO, FACTOR_SALIDA_ARMADO, FACTOR_SALIDA_LECTURA,
    Fuente, Lote, MARGEN_REINTENTOS, RECORTE_DOCUMENTO, RECORTE_INVESTIGACION, TipoFuente,
};
use crate::conversaciones::{leer_copia, listar_copias, numero_de_ancla};
use crate::documento::huella;
use crate::git::{self, CommitLog};
use crate::indice::Indice;
use crate::proyectos::{ProyectoConfig, normalizar, relativa, ubicacion_de};
use crate::secretos::Filtro;
use crate::vigilante::compilar_globs;

/// Una fuente del plan que ya no existe: un documento que salió del índice (un miembro de zip
/// incluido), una copia de conversación borrada o sin los mensajes del rango, o un rango de
/// commits que ya no resuelve. La lectura la salta en vez de fallar el lote entero.
#[derive(Debug)]
pub struct FuenteNoDisponible {
    pub motivo: String,
}

impl fmt::Display for FuenteNoDisponible {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fuente no disponible: {}", self.motivo)
    }
}

impl std::error::Error for FuenteNoDisponible {}

/// Lo que `materializar` necesita para encontrar el material de una fuente.
pub struct Contexto<'a> {
    pub indice: &'a Indice,
    /// Raíz de la biblioteca: las copias viven en `<biblioteca>/<slug>/conversaciones/`.
    pub biblioteca: &'a Path,
    pub proyecto: &'a ProyectoConfig,
}

/// Las fuentes del proyecto: sus documentos indexados, sus copias de conversaciones y el
/// historial de cada repositorio git; las conversaciones y los historiales se parten en rangos
/// de hasta `tope` caracteres.
pub fn inventario(
    indice: &Indice,
    biblioteca: &Path,
    proyecto: &ProyectoConfig,
    tope: usize,
) -> Result<Vec<Fuente>> {
    inventario_fechado(indice, biblioteca, proyecto, tope, Utc::now())
}

/// Como `inventario`; `ahora` (la fecha del plan) fecha los documentos sin fecha en el índice.
pub(crate) fn inventario_fechado(
    indice: &Indice,
    biblioteca: &Path,
    proyecto: &ProyectoConfig,
    tope: usize,
    ahora: DateTime<Utc>,
) -> Result<Vec<Fuente>> {
    let mut fuentes = documentos(indice, proyecto, ahora)?;
    fuentes.extend(conversaciones(biblioteca, proyecto, tope)?);
    fuentes.extend(commits(proyecto, tope));
    Ok(fuentes)
}

/// Documentos del proyecto, sin los excluidos y sin cuerpos repetidos. De dos cuerpos iguales
/// queda el de la primera ubicación de `proyecto.toml` y, dentro de ella, el de ruta menor; los
/// de fuera de toda ubicación van después de todas.
fn documentos(indice: &Indice, proyecto: &ProyectoConfig, ahora: DateTime<Utc>) -> Result<Vec<Fuente>> {
    let config = &proyecto.reconstruccion;
    let investigacion =
        compilar_globs(&config.investigacion).context("leer reconstruccion.investigacion")?;
    let excluir = compilar_globs(&config.excluir).context("leer reconstruccion.excluir")?;
    let filtro = Filtro::nuevo();
    let mut elegidos: HashMap<String, ((usize, String), Fuente)> = HashMap::new();
    for documento in indice.documentos_de_proyecto(&proyecto.slug)? {
        let ruta = ruta_de_documento(&documento.id);
        // La ubicación más profunda que contiene el documento; los globs son relativos a ella.
        let (orden, recorte) = match ubicacion_de(std::slice::from_ref(proyecto), ruta) {
            Some((_, ubicacion)) => {
                let relativa = normalizar(&relativa(ubicacion, ruta));
                if excluir.is_match(&relativa) {
                    continue;
                }
                let orden = proyecto
                    .ubicaciones
                    .iter()
                    .position(|otra| std::ptr::eq(otra, ubicacion))
                    .unwrap_or(usize::MAX);
                let recorte = if investigacion.is_match(&relativa) {
                    RECORTE_INVESTIGACION
                } else {
                    RECORTE_DOCUMENTO
                };
                (orden, recorte)
            }
            None => (usize::MAX, RECORTE_DOCUMENTO),
        };
        let fecha = fecha_de_documento(&documento.fecha).unwrap_or(ahora);
        // Se mide el texto que `materializar` enviará: encabezado, recorte y filtro incluidos.
        let caracteres = texto_de_documento(&documento.id, fecha, &documento.cuerpo, recorte, &filtro)
            .chars()
            .count();
        let fuente = Fuente {
            tipo: TipoFuente::Documento,
            clave: documento.id.clone(),
            fecha,
            caracteres,
            desde: None,
            hasta: None,
            recorte: Some(recorte),
        };
        let prioridad = (orden, documento.id);
        match elegidos.entry(huella(&documento.cuerpo)) {
            Entry::Vacant(hueco) => {
                hueco.insert((prioridad, fuente));
            }
            Entry::Occupied(mut ocupado) => {
                if prioridad < ocupado.get().0 {
                    ocupado.insert((prioridad, fuente));
                }
            }
        }
    }
    let mut elegidos: Vec<_> = elegidos.into_values().collect();
    elegidos.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(elegidos.into_iter().map(|(_, fuente)| fuente).collect())
}

/// La ruta absoluta (normalizada) de un documento: su id sin `doc:`. Un miembro de zip
/// (`doc:<zip>!<miembro>`) usa la ruta del zip.
fn ruta_de_documento(id: &str) -> &str {
    let ruta = id.strip_prefix("doc:").unwrap_or(id);
    match ruta.find(".zip!") {
        Some(posicion) => &ruta[..posicion + ".zip".len()],
        None => ruta,
    }
}

/// Fecha del índice en RFC 3339 o `AAAA-MM-DD` (medianoche UTC).
fn fecha_de_documento(texto: &str) -> Option<DateTime<Utc>> {
    if let Ok(fecha) = DateTime::parse_from_rfc3339(texto) {
        return Some(fecha.with_timezone(&Utc));
    }
    let dia = NaiveDate::parse_from_str(texto, "%Y-%m-%d").ok()?;
    Some(dia.and_hms_opt(0, 0, 0)?.and_utc())
}

/// Una fuente por copia, o varias si la copia pasa de `tope`: se parte por rangos de mensajes,
/// siempre en un `### m<n>`. Cada mensaje se mide como el bloque que `materializar` enviará, con
/// su encabezado. Se recorren todas las herramientas de `conversaciones/`.
fn conversaciones(biblioteca: &Path, proyecto: &ProyectoConfig, tope: usize) -> Result<Vec<Fuente>> {
    let raiz = biblioteca.join(&proyecto.slug).join("conversaciones");
    let entradas = match fs::read_dir(&raiz) {
        Ok(entradas) => entradas,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("listar {}", raiz.display())),
    };
    let mut herramientas = Vec::new();
    for entrada in entradas {
        let entrada = entrada.with_context(|| format!("listar {}", raiz.display()))?;
        if entrada.file_type()?.is_dir() {
            herramientas.push(entrada.file_name().to_string_lossy().into_owned());
        }
    }
    herramientas.sort();

    let filtro = Filtro::nuevo();
    let mut fuentes = Vec::new();
    for herramienta in &herramientas {
        for (ruta, encabezado) in listar_copias(&raiz, herramienta)? {
            if proyecto.reconstruccion.excluir_sesiones.contains(&encabezado.sesion) {
                continue;
            }
            let (_, cuerpo) = leer_copia(&ruta)?;
            let clave = format!("conv:{}:{}", encabezado.herramienta, encabezado.sesion);
            let secciones = secciones(&cuerpo);
            let tamanos: Vec<usize> = secciones
                .iter()
                .map(|seccion| {
                    bloque_de_mensaje(&clave, seccion, encabezado.inicio, &filtro)
                        .0
                        .chars()
                        .count()
                })
                .collect();
            // Los bloques del material van separados por un salto de línea.
            for (rango, caracteres) in rangos(&tamanos, 1, tope) {
                let tramo = &secciones[rango];
                let (Some(primero), Some(ultimo)) = (tramo.first(), tramo.last()) else {
                    continue;
                };
                fuentes.push(Fuente {
                    tipo: TipoFuente::Conversacion,
                    clave: clave.clone(),
                    fecha: primero.fecha.unwrap_or(encabezado.inicio),
                    caracteres,
                    desde: Some(primero.n),
                    hasta: Some(ultimo.n),
                    recorte: None,
                });
            }
        }
    }
    Ok(fuentes)
}

/// Un mensaje de una copia: desde su `### m<n>` hasta el siguiente.
struct Seccion<'a> {
    n: usize,
    rol: &'a str,
    fecha: Option<DateTime<Utc>>,
    /// El texto del mensaje, sin la línea del ancla.
    texto: &'a str,
}

fn secciones(cuerpo: &str) -> Vec<Seccion<'_>> {
    let mut anclas = Vec::new();
    let mut inicio = 0;
    for linea in cuerpo.split_inclusive('\n') {
        if let Some(n) = numero_de_ancla(linea) {
            anclas.push((n, inicio, linea));
        }
        inicio += linea.len();
    }
    anclas
        .iter()
        .enumerate()
        .map(|(indice, &(n, desde, ancla))| {
            let hasta = anclas.get(indice + 1).map_or(cuerpo.len(), |siguiente| siguiente.1);
            // El ancla es `### m<n> · <rol> · <fecha>`, ya validada por `numero_de_ancla`.
            let mut partes = ancla.trim_end().split(" · ").skip(1);
            let rol = partes.next().unwrap_or_default();
            let fecha = partes
                .next()
                .and_then(|fecha| DateTime::parse_from_rfc3339(fecha).ok())
                .map(|fecha| fecha.with_timezone(&Utc));
            Seccion {
                n,
                rol,
                fecha,
                texto: &cuerpo[desde + ancla.len()..hasta],
            }
        })
        .collect()
}

/// Agrupa piezas seguidas (mensajes o commits) en rangos de índices cuyo texto cabe en `tope`,
/// y devuelve cada rango con sus caracteres. `tamanos` son los caracteres de cada pieza y
/// `separador` los que se agregan entre dos piezas seguidas. Una pieza que sola pasa de `tope`
/// queda en un rango propio: nunca se corta una pieza.
fn rangos(tamanos: &[usize], separador: usize, tope: usize) -> Vec<(Range<usize>, usize)> {
    let mut rangos = Vec::new();
    let mut inicio = 0;
    let mut acumulado = 0;
    for (indice, &tamano) in tamanos.iter().enumerate() {
        if indice > inicio && acumulado + separador + tamano > tope {
            rangos.push((inicio..indice, acumulado));
            inicio = indice;
            acumulado = 0;
        }
        acumulado += tamano + if indice > inicio { separador } else { 0 };
    }
    if inicio < tamanos.len() {
        rangos.push((inicio..tamanos.len(), acumulado));
    }
    rangos
}

/// Las fuentes de commits del proyecto. Cada historia entra una sola vez: un checkout y sus
/// worktrees comparten la carpeta común de git, y la aporta la primera de esas ubicaciones en
/// `proyecto.toml`. Los commits, del más antiguo al más nuevo, se parten en rangos
/// `desde..=hasta` (posiciones desde 1) cuyo texto cabe en `tope`; cada rango se fecha con su
/// primer commit. Si git falla (la ubicación ya no existe, por ejemplo) se avisa y la ubicación
/// queda sin commits.
fn commits(proyecto: &ProyectoConfig, tope: usize) -> Vec<Fuente> {
    let filtro = Filtro::nuevo();
    let mut historias = HashSet::new();
    let mut fuentes = Vec::new();
    for ubicacion in proyecto.ubicaciones.iter().filter(|ubicacion| ubicacion.tipo == "git") {
        let carpeta = Path::new(&ubicacion.ruta);
        let historia = match git::directorio_comun(carpeta) {
            Ok(comun) => normalizar(&comun.to_string_lossy()),
            Err(error) => {
                tracing::warn!(ruta = %ubicacion.ruta, "No se pudo leer el repositorio; la ubicación queda sin commits: {error:#}");
                continue;
            }
        };
        if historias.contains(&historia) {
            continue;
        }
        let commits = match git::log(carpeta) {
            Ok(commits) => commits,
            Err(error) => {
                tracing::warn!(ruta = %ubicacion.ruta, "No se pudo leer el historial; la ubicación queda sin commits: {error:#}");
                continue;
            }
        };
        historias.insert(historia);
        let bloques = bloques_de_commits(&commits, &filtro);
        let tamanos: Vec<usize> = bloques.iter().map(|(texto, _)| texto.chars().count()).collect();
        for (rango, caracteres) in rangos(&tamanos, 1, tope) {
            fuentes.push(Fuente {
                tipo: TipoFuente::Commits,
                clave: format!("commits:{}", ubicacion.ruta),
                fecha: commits[rango.start].fecha,
                caracteres,
                desde: Some(rango.start + 1),
                hasta: Some(rango.end),
                recorte: None,
            });
        }
    }
    fuentes
}

/// El texto filtrado de una fuente y las referencias que puede citar. Cada referencia es un
/// bloque que empieza con `referencia: <ref> · <clase> · <fecha>`. El texto mide exactamente lo
/// que contó el inventario: las dos partes arman cada bloque con las mismas funciones. Una fuente
/// que ya no existe devuelve un `FuenteNoDisponible`.
pub fn materializar(fuente: &Fuente, contexto: &Contexto) -> Result<(String, Vec<String>)> {
    let filtro = Filtro::nuevo();
    match fuente.tipo {
        TipoFuente::Documento => documento(fuente, contexto, &filtro),
        TipoFuente::Conversacion => conversacion(fuente, contexto, &filtro),
        TipoFuente::Commits => rango_de_commits(fuente, &filtro),
    }
}

fn no_disponible(motivo: String) -> anyhow::Error {
    FuenteNoDisponible { motivo }.into()
}

/// Los commits `desde..=hasta` de la ubicación de la clave, en el orden de `git::log`. Una
/// ubicación que ya no existe, o un historial que ya no tiene esos commits, es una fuente no
/// disponible; cualquier otro fallo de git es un error.
fn rango_de_commits(fuente: &Fuente, filtro: &Filtro) -> Result<(String, Vec<String>)> {
    let ruta = fuente
        .clave
        .strip_prefix("commits:")
        .with_context(|| format!("clave de commits inválida: {}", fuente.clave))?;
    if !Path::new(ruta).is_dir() {
        return Err(no_disponible(format!("la ubicación {ruta} ya no existe")));
    }
    let bloques = bloques_de_commits(&git::log(Path::new(ruta))?, filtro);
    let desde = fuente.desde.unwrap_or(1);
    let hasta = fuente.hasta.unwrap_or(bloques.len());
    if !(1 <= desde && desde <= hasta && hasta <= bloques.len()) {
        return Err(no_disponible(format!(
            "el historial de {ruta} ya no tiene los commits {desde}..={hasta}"
        )));
    }
    let tramo = &bloques[desde - 1..hasta];
    let texto = tramo.iter().map(|(texto, _)| texto.as_str()).collect::<Vec<_>>().join("\n");
    Ok((texto, tramo.iter().map(|(_, referencia)| referencia.clone()).collect()))
}

fn encabezado(texto: &mut String, referencia: &str, clase: &str, fecha: DateTime<Utc>) {
    let fecha = fecha.to_rfc3339_opts(SecondsFormat::Secs, true);
    let _ = writeln!(texto, "referencia: {referencia} · {clase} · {fecha}");
}

/// El texto filtrado de un documento en el material: su encabezado y su cuerpo, recortado a
/// `recorte` caracteres. Lo usan el inventario, para medirlo, y `materializar`.
fn texto_de_documento(
    clave: &str,
    fecha: DateTime<Utc>,
    cuerpo: &str,
    recorte: usize,
    filtro: &Filtro,
) -> String {
    let mut texto = String::new();
    encabezado(&mut texto, clave, "documento", fecha);
    match cuerpo.char_indices().nth(recorte) {
        Some((fin, _)) => {
            texto.push_str(&cuerpo[..fin]);
            let _ = write!(texto, " [recortado a {recorte} caracteres]");
        }
        None => texto.push_str(cuerpo),
    }
    texto.push('\n');
    filtro.filtrar(&texto).texto
}

fn documento(fuente: &Fuente, contexto: &Contexto, filtro: &Filtro) -> Result<(String, Vec<String>)> {
    let Some(documento) = contexto.indice.obtener(&fuente.clave)? else {
        return Err(no_disponible(format!("el documento {} ya no está en el índice", fuente.clave)));
    };
    let recorte = fuente.recorte.unwrap_or(RECORTE_DOCUMENTO);
    let texto = texto_de_documento(&fuente.clave, fuente.fecha, &documento.cuerpo, recorte, filtro);
    Ok((texto, vec![fuente.clave.clone()]))
}

/// El encabezado de un mensaje en el material: su línea `referencia:` y su línea `rol:`. Es el
/// mismo para la medición del inventario y para `conversacion()`.
fn encabezado_de_mensaje(referencia: &str, fecha: DateTime<Utc>, rol: &str) -> String {
    let mut texto = String::new();
    encabezado(&mut texto, referencia, "conversación", fecha);
    let _ = writeln!(texto, "rol: {rol}");
    texto
}

/// El bloque filtrado de un mensaje de la copia `clave` (`conv:<h>:<s>`) y su referencia
/// `conv:<h>:<s>#m<n>`. `inicio` fecha los mensajes sin fecha.
fn bloque_de_mensaje(
    clave: &str,
    seccion: &Seccion,
    inicio: DateTime<Utc>,
    filtro: &Filtro,
) -> (String, String) {
    let referencia = format!("{clave}#m{}", seccion.n);
    let mut texto = encabezado_de_mensaje(&referencia, seccion.fecha.unwrap_or(inicio), seccion.rol);
    let _ = writeln!(texto, "{}", seccion.texto.trim());
    (filtro.filtrar(&texto).texto, referencia)
}

/// Un bloque por mensaje del rango `desde..=hasta`, separados por un salto de línea.
fn conversacion(fuente: &Fuente, contexto: &Contexto, filtro: &Filtro) -> Result<(String, Vec<String>)> {
    let (herramienta, sesion) = fuente
        .clave
        .strip_prefix("conv:")
        .and_then(|resto| resto.split_once(':'))
        .with_context(|| format!("clave de conversación inválida: {}", fuente.clave))?;
    let ruta = contexto
        .biblioteca
        .join(&contexto.proyecto.slug)
        .join("conversaciones")
        .join(herramienta)
        .join(format!("{sesion}.md"));
    if !ruta.is_file() {
        return Err(no_disponible(format!("la copia de {} ya no existe", fuente.clave)));
    }
    let (encabezado_copia, cuerpo) = leer_copia(&ruta)?;
    let desde = fuente.desde.unwrap_or(0);
    let hasta = fuente.hasta.unwrap_or(usize::MAX);
    let mut bloques = Vec::new();
    let mut referencias = Vec::new();
    for seccion in secciones(&cuerpo) {
        if !(desde..=hasta).contains(&seccion.n) {
            continue;
        }
        let (bloque, referencia) = bloque_de_mensaje(&fuente.clave, &seccion, encabezado_copia.inicio, filtro);
        bloques.push(bloque);
        referencias.push(referencia);
    }
    if referencias.is_empty() {
        return Err(no_disponible(format!(
            "la conversación {} ya no tiene mensajes en el rango {desde}..={hasta}",
            fuente.clave
        )));
    }
    Ok((bloques.join("\n"), referencias))
}

/// Un bloque filtrado por commit, en el orden de `commits`, con su referencia `commit:<hash>`.
/// El material de un rango son sus bloques unidos con `\n` (una línea en blanco entre ellos).
fn bloques_de_commits(commits: &[CommitLog], filtro: &Filtro) -> Vec<(String, String)> {
    commits
        .iter()
        .map(|commit| {
            let referencia = format!("commit:{}", commit.hash);
            let mut texto = String::new();
            encabezado(&mut texto, &referencia, "commit", commit.fecha);
            let _ = writeln!(texto, "autor: {}", commit.autor);
            if !commit.decoraciones.is_empty() {
                let _ = writeln!(texto, "decoraciones: {}", commit.decoraciones);
            }
            let _ = writeln!(texto, "{}", commit.mensaje);
            if commit.archivos.is_empty() {
                texto.push_str("Archivos: (ninguno)\n");
            } else {
                let _ = writeln!(texto, "Archivos: {}", commit.archivos.join(", "));
            }
            (filtro.filtrar(&texto).texto, referencia)
        })
        .collect()
}

/// Reparte las fuentes, en orden de fecha, en lotes de hasta `tope` caracteres numerados
/// `L0001`, `L0002`, … Los caracteres de un lote son los de su material: sus fuentes más el salto
/// de línea que las separa. Una fuente que sola pasa de `tope` queda en un lote propio.
pub fn partir_en_lotes(mut fuentes: Vec<Fuente>, tope: usize) -> Vec<Lote> {
    fuentes.sort_by_key(|fuente| fuente.fecha);
    let mut lotes: Vec<Lote> = Vec::new();
    for fuente in fuentes {
        match lotes.last_mut() {
            Some(lote) if lote.caracteres + 1 + fuente.caracteres <= tope => {
                lote.caracteres += 1 + fuente.caracteres;
                lote.fuentes.push(fuente);
            }
            _ => lotes.push(Lote {
                id: format!("L{:04}", lotes.len() + 1),
                caracteres: fuente.caracteres,
                fuentes: vec![fuente],
            }),
        }
    }
    lotes
}

/// Tokens de entrada y de salida que costará reconstruir `caracteres` de material: la
/// lectura más el armado que consume lo que la lectura extrae, con margen para reintentos.
pub fn estimar_caracteres(caracteres: usize) -> (u64, u64) {
    let t = caracteres as f64 / CARACTERES_POR_TOKEN;
    let salida_lectura = t * FACTOR_SALIDA_LECTURA;
    let entrada = (t + salida_lectura * FACTOR_ENTRADA_ARMADO) * MARGEN_REINTENTOS;
    let salida = (salida_lectura + t * FACTOR_SALIDA_ARMADO) * MARGEN_REINTENTOS;
    (entrada.round() as u64, salida.round() as u64)
}
