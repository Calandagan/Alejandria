//! Reconstrucción de la historia de un proyecto: inventario de fuentes (documentos, copias de
//! conversaciones y commits), lotes y estimación del costo antes de que el usuario la apruebe.
//! Aprobada, una pasada de lectura extrae de cada lote hechos citados y el armado los convierte
//! en páginas, fase por fase.

pub mod armado;
pub mod ideas;
pub mod inventario;
pub mod lectura;
pub mod linea;
pub mod zip;

pub use armado::validar_pagina_componente;
pub use ideas::{id_decision, id_idea};
pub use inventario::{
    Contexto, FuenteNoDisponible, estimar_caracteres, inventario, materializar, partir_en_lotes,
};
pub use lectura::{MAX_HECHOS_POR_LOTE, sobrecosto_lectura, validar_hechos};
pub use linea::{MAX_CAMBIOS_POR_OBJETIVO, id_reconstruido};

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::biblioteca::escribir_atomico;
use crate::escriba::{FALLO_VALIDACION, PRESUPUESTO_AGOTADO, instrucciones};
use crate::indice::{Indice, TipoTrabajo};
use crate::modelo::{EstadoDecision, EstadoIdea};
use crate::proyectos::ProyectoConfig;
use crate::secretos::Filtro;

/// Caracteres que entran de un documento de investigación (`reconstruccion.investigacion`).
pub const RECORTE_INVESTIGACION: usize = 4_000;
/// Caracteres que entran de cualquier otro documento.
pub const RECORTE_DOCUMENTO: usize = 30_000;
/// Caracteres por lote (≈ 51 K tokens, debajo de los 100 K de la tarifa baja de Haiku).
pub const TOPE_LOTE_CARACTERES: usize = 180_000;
pub const CARACTERES_POR_TOKEN: f64 = 3.5;
/// Salida de la lectura, como fracción de su entrada.
pub const FACTOR_SALIDA_LECTURA: f64 = 0.12;
/// Entrada del armado, como múltiplo de la salida de la lectura.
pub const FACTOR_ENTRADA_ARMADO: f64 = 1.5;
/// Salida del armado, como fracción de la entrada de la lectura.
pub const FACTOR_SALIDA_ARMADO: f64 = 0.05;
pub const MARGEN_REINTENTOS: f64 = 1.10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoFuente {
    Documento,
    Conversacion,
    Commits,
}

/// Una unidad del inventario. `clave` es el id del documento (`doc:…`), `conv:<h>:<s>` para
/// una conversación (con `desde` y `hasta` como números de mensaje) o `commits:<ubicación>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fuente {
    pub tipo: TipoFuente,
    pub clave: String,
    pub fecha: DateTime<Utc>,
    pub caracteres: usize,
    pub desde: Option<usize>,
    pub hasta: Option<usize>,
    /// Caracteres que entran de un documento.
    pub recorte: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lote {
    /// `L0001`, `L0002`, … en orden de fecha.
    pub id: String,
    pub fuentes: Vec<Fuente>,
    pub caracteres: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimacion {
    pub fuentes: usize,
    pub lotes: usize,
    pub caracteres: usize,
    pub tokens_entrada: u64,
    pub tokens_salida: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub proyecto: String,
    pub creado: DateTime<Utc>,
    pub lotes: Vec<Lote>,
    pub estimacion: Estimacion,
    pub aprobado_tokens: Option<u64>,
    pub aprobado: Option<DateTime<Utc>>,
    pub terminado: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoHecho {
    Cambio,
    Idea,
    Decision,
    Estado,
}

impl TipoHecho {
    fn nombre(self) -> &'static str {
        match self {
            TipoHecho::Cambio => "cambio",
            TipoHecho::Idea => "idea",
            TipoHecho::Decision => "decision",
            TipoHecho::Estado => "estado",
        }
    }
}

/// Una afirmación breve sobre el proyecto que la pasada de lectura extrajo de un lote, con las
/// referencias que cita.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hecho {
    pub lote: String,
    pub fecha: NaiveDate,
    pub tipo: TipoHecho,
    pub titulo: String,
    pub texto: String,
    pub componentes: Vec<String>,
    pub estado_idea: Option<EstadoIdea>,
    pub estado_decision: Option<EstadoDecision>,
    pub fuentes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoManifiesto {
    EnProgreso,
    Hecho,
}

/// Lo que el armado de un objetivo lleva escrito. La fase siguiente empieza cuando todos los
/// objetivos de la anterior tienen su manifiesto en `Hecho`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifiesto {
    pub objetivo: String,
    pub estado: EstadoManifiesto,
    pub escritos: Vec<String>,
}

/// Fases del armado, en el orden en que se encolan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fase {
    Componentes,
    Ficha,
    Linea,
    IdeasYDecisiones,
}

const FASES: [Fase; 4] = [Fase::Componentes, Fase::Ficha, Fase::Linea, Fase::IdeasYDecisiones];

/// Carpeta de trabajo de la reconstrucción de un proyecto: `datos/reconstruccion/<slug>`.
pub fn carpeta(datos: &Path, slug: &str) -> PathBuf {
    datos.join("reconstruccion").join(slug)
}

fn ruta_plan(datos: &Path, slug: &str) -> PathBuf {
    carpeta(datos, slug).join("plan.json")
}

/// Guarda `plan.json` con escritura atómica. El plan solo lleva claves, cantidades y fechas.
pub fn guardar_plan(datos: &Path, plan: &Plan) -> Result<()> {
    let destino = carpeta(datos, &plan.proyecto);
    fs::create_dir_all(&destino)
        .with_context(|| format!("crear la carpeta de reconstrucción {}", destino.display()))?;
    let json = serde_json::to_string_pretty(plan).context("serializar el plan de reconstrucción")?;
    escribir_atomico(&ruta_plan(datos, &plan.proyecto), json.as_bytes())
}

/// El plan guardado del proyecto, o `None` si todavía no se estimó.
pub fn cargar_plan(datos: &Path, slug: &str) -> Result<Option<Plan>> {
    let ruta = ruta_plan(datos, slug);
    let texto = match fs::read_to_string(&ruta) {
        Ok(texto) => texto,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("leer {}", ruta.display())),
    };
    let plan = serde_json::from_str(&texto).with_context(|| format!("interpretar {}", ruta.display()))?;
    Ok(Some(plan))
}

/// Arma el inventario, lo parte en lotes, estima el costo y guarda el plan. Un plan ya
/// aprobado no se reemplaza: la reconstrucción en curso depende de sus lotes.
pub fn estimar(
    indice: &Indice,
    biblioteca: &Path,
    proyecto: &ProyectoConfig,
    datos: &Path,
    ahora: DateTime<Utc>,
) -> Result<Plan> {
    if cargar_plan(datos, &proyecto.slug)?.is_some_and(|plan| plan.aprobado.is_some()) {
        bail!(
            "La reconstrucción de {} ya está aprobada; no se vuelve a estimar.",
            proyecto.slug
        );
    }
    let fuentes =
        inventario::inventario_fechado(indice, biblioteca, proyecto, TOPE_LOTE_CARACTERES, ahora)?;
    let cantidad_fuentes = fuentes.len();
    let lotes = partir_en_lotes(fuentes, TOPE_LOTE_CARACTERES);
    let (tokens_entrada, tokens_salida) = lotes
        .iter()
        .map(|lote| estimar_caracteres(lote.caracteres))
        .fold((0, 0), |(entrada, salida), (e, s)| (entrada + e, salida + s));
    let tokens_entrada = tokens_entrada + tokens_de_sobrecosto(sobrecosto_fijo(proyecto, &lotes));
    let plan = Plan {
        proyecto: proyecto.slug.clone(),
        creado: ahora,
        estimacion: Estimacion {
            fuentes: cantidad_fuentes,
            lotes: lotes.len(),
            caracteres: lotes.iter().map(|lote| lote.caracteres).sum(),
            tokens_entrada,
            tokens_salida,
        },
        lotes,
        aprobado_tokens: None,
        aprobado: None,
        terminado: None,
    };
    guardar_plan(datos, &plan)?;
    Ok(plan)
}

/// Caracteres que se envían en cada llamada además del material: en cada lote de lectura, la
/// instrucción `LECTURA` y la lista de componentes; en cada objetivo de armado, su instrucción.
/// Los objetivos de armado se conocen recién al leer, así que se cuentan los que puede haber:
/// una página por componente del proyecto, la ficha, una línea por mes entre la primera y la
/// última fuente, y un grupo de ideas y otro de decisiones por componente más el general.
fn sobrecosto_fijo(proyecto: &ProyectoConfig, lotes: &[Lote]) -> usize {
    if lotes.is_empty() {
        return 0;
    }
    let largo = |instruccion: &str| instruccion.chars().count();
    let fechas = lotes.iter().flat_map(|lote| &lote.fuentes).map(|fuente| fuente.fecha);
    let indice_de_mes = |fecha: DateTime<Utc>| fecha.year() * 12 + fecha.month0() as i32;
    let (primero, ultimo) = fechas.fold((i32::MAX, i32::MIN), |(primero, ultimo), fecha| {
        (primero.min(indice_de_mes(fecha)), ultimo.max(indice_de_mes(fecha)))
    });
    let meses = usize::try_from(ultimo - primero + 1).unwrap_or(1);
    let componentes = proyecto.componentes.len();
    let lectura = lotes.len() * sobrecosto_lectura(proyecto);
    let armado = componentes * largo(instrucciones::COMPONENTE)
        + largo(instrucciones::FICHA_RECONSTRUIDA)
        + meses * largo(instrucciones::LINEA)
        + (componentes + 1) * (largo(instrucciones::IDEAS) + largo(instrucciones::DECISIONES));
    lectura + armado
}

/// Tokens de entrada que suman `caracteres` fijos, con el mismo margen para reintentos que el
/// material: cada reintento los vuelve a enviar.
fn tokens_de_sobrecosto(caracteres: usize) -> u64 {
    (caracteres as f64 / CARACTERES_POR_TOKEN * MARGEN_REINTENTOS).round() as u64
}

/// Resumen de la estimación para mostrar antes de aprobar.
pub fn informe_estimacion(plan: &Plan) -> String {
    let contar = |tipo: TipoFuente| {
        plan.lotes
            .iter()
            .flat_map(|lote| &lote.fuentes)
            .filter(|fuente| fuente.tipo == tipo)
            .count()
    };
    let estimacion = &plan.estimacion;
    format!(
        "Fuentes: {} (documentos {}, conversaciones {}, commits {})\n\
         Lotes: {}\n\
         Caracteres: {}\n\
         Tokens estimados: entrada {}, salida {}, total {}",
        estimacion.fuentes,
        contar(TipoFuente::Documento),
        contar(TipoFuente::Conversacion),
        contar(TipoFuente::Commits),
        estimacion.lotes,
        estimacion.caracteres,
        estimacion.tokens_entrada,
        estimacion.tokens_salida,
        estimacion.tokens_entrada + estimacion.tokens_salida,
    )
}

fn ruta_hechos(datos: &Path, slug: &str, lote: &str) -> PathBuf {
    carpeta(datos, slug).join("hechos").join(format!("{lote}.json"))
}

fn ruta_manifiesto(datos: &Path, slug: &str, objetivo: &str) -> PathBuf {
    carpeta(datos, slug)
        .join("armado")
        .join(format!("{}.json", objetivo.replace(':', "_")))
}

/// Escribe `valor` en JSON con escritura atómica; cada texto pasa antes por `Filtro`.
fn escribir_json_filtrado(ruta: &Path, valor: &impl Serialize) -> Result<()> {
    let mut json = serde_json::to_value(valor).context("serializar a JSON")?;
    filtrar_textos(&mut json, &Filtro::nuevo());
    let destino = ruta.parent().context("falta la carpeta del archivo")?;
    fs::create_dir_all(destino).with_context(|| format!("crear la carpeta {}", destino.display()))?;
    escribir_atomico(ruta, serde_json::to_string_pretty(&json)?.as_bytes())
}

fn filtrar_textos(valor: &mut Value, filtro: &Filtro) {
    match valor {
        Value::String(texto) => *texto = filtro.filtrar(texto).texto,
        Value::Array(lista) => lista.iter_mut().for_each(|hijo| filtrar_textos(hijo, filtro)),
        Value::Object(mapa) => mapa.values_mut().for_each(|hijo| filtrar_textos(hijo, filtro)),
        _ => {}
    }
}

/// El JSON de `ruta`, o `None` si el archivo no existe.
fn leer_json<T: DeserializeOwned>(ruta: &Path) -> Result<Option<T>> {
    let texto = match fs::read_to_string(ruta) {
        Ok(texto) => texto,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("leer {}", ruta.display())),
    };
    let valor = serde_json::from_str(&texto).with_context(|| format!("interpretar {}", ruta.display()))?;
    Ok(Some(valor))
}

/// Guarda los hechos de un lote en `hechos/<lote>.json`, filtrados y con escritura atómica.
pub fn guardar_hechos(datos: &Path, slug: &str, lote: &str, hechos: &[Hecho]) -> Result<()> {
    escribir_json_filtrado(&ruta_hechos(datos, slug, lote), &hechos)
}

/// Los hechos de todos los lotes leídos, ordenados por fecha (y, en la misma fecha, por lote).
pub fn cargar_hechos(datos: &Path, slug: &str) -> Result<Vec<Hecho>> {
    let raiz = carpeta(datos, slug).join("hechos");
    let entradas = match fs::read_dir(&raiz) {
        Ok(entradas) => entradas,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("listar {}", raiz.display())),
    };
    let mut rutas = Vec::new();
    for entrada in entradas {
        let ruta = entrada.with_context(|| format!("listar {}", raiz.display()))?.path();
        // Los temporales de la escritura atómica empiezan con un punto y terminan en `.tmp`.
        if ruta.extension().is_some_and(|extension| extension == "json") {
            rutas.push(ruta);
        }
    }
    rutas.sort();
    let mut hechos = Vec::new();
    for ruta in rutas {
        hechos.extend(leer_json::<Vec<Hecho>>(&ruta)?.unwrap_or_default());
    }
    hechos.sort_by_key(|hecho| hecho.fecha);
    Ok(hechos)
}

pub fn leer_manifiesto(datos: &Path, slug: &str, objetivo: &str) -> Result<Option<Manifiesto>> {
    leer_json(&ruta_manifiesto(datos, slug, objetivo))
}

/// Guarda el manifiesto en `armado/<objetivo con ':' cambiado por '_'>.json`.
pub fn guardar_manifiesto(datos: &Path, slug: &str, manifiesto: &Manifiesto) -> Result<()> {
    escribir_json_filtrado(&ruta_manifiesto(datos, slug, &manifiesto.objetivo), manifiesto)
}

/// Cada objetivo de la fase con los hechos que le tocan, en orden de fecha:
/// - `componente:<c>`: los hechos que nombran a `c`, para cada componente del proyecto con alguno.
/// - `ficha`: los hechos `estado`.
/// - `linea:<AAAA-MM>`: los hechos `cambio` de cada mes.
/// - `ideas:<grupo>` y `decisiones:<grupo>`: las ideas y las decisiones; el grupo es el primer
///   componente del hecho o `general`.
///
/// Un mes o un grupo cuyos hechos en texto pasan de `TOPE_LOTE_CARACTERES` se parte, en orden de
/// fecha, en `<objetivo>:<p>` con `p` desde 1.
pub fn objetivos_de_fase<'a>(
    fase: Fase,
    hechos: &'a [Hecho],
    proyecto: &ProyectoConfig,
) -> Vec<(String, Vec<&'a Hecho>)> {
    match fase {
        Fase::Componentes => proyecto
            .componentes
            .iter()
            .filter_map(|componente| {
                let suyos = en_orden(hechos.iter().filter(|hecho| hecho.componentes.contains(componente)));
                (!suyos.is_empty()).then(|| (format!("componente:{componente}"), suyos))
            })
            .collect(),
        Fase::Ficha => vec![(
            "ficha".to_owned(),
            en_orden(hechos.iter().filter(|hecho| hecho.tipo == TipoHecho::Estado)),
        )],
        Fase::Linea => {
            let mut meses: BTreeMap<String, Vec<&Hecho>> = BTreeMap::new();
            for hecho in hechos.iter().filter(|hecho| hecho.tipo == TipoHecho::Cambio) {
                meses.entry(hecho.fecha.format("%Y-%m").to_string()).or_default().push(hecho);
            }
            meses
                .into_iter()
                .flat_map(|(mes, suyos)| partir(format!("linea:{mes}"), en_orden(suyos)))
                .collect()
        }
        Fase::IdeasYDecisiones => {
            let mut objetivos = por_grupo("ideas", TipoHecho::Idea, hechos);
            objetivos.extend(por_grupo("decisiones", TipoHecho::Decision, hechos));
            objetivos
        }
    }
}

fn en_orden<'a>(hechos: impl IntoIterator<Item = &'a Hecho>) -> Vec<&'a Hecho> {
    let mut hechos: Vec<_> = hechos.into_iter().collect();
    hechos.sort_by_key(|hecho| hecho.fecha);
    hechos
}

fn por_grupo<'a>(prefijo: &str, tipo: TipoHecho, hechos: &'a [Hecho]) -> Vec<(String, Vec<&'a Hecho>)> {
    let mut grupos: BTreeMap<&str, Vec<&Hecho>> = BTreeMap::new();
    for hecho in hechos.iter().filter(|hecho| hecho.tipo == tipo) {
        let grupo = hecho.componentes.first().map_or("general", String::as_str);
        grupos.entry(grupo).or_default().push(hecho);
    }
    grupos
        .into_iter()
        .flat_map(|(grupo, suyos)| partir(format!("{prefijo}:{grupo}"), en_orden(suyos)))
        .collect()
}

/// Deja `objetivo` entero si sus hechos en texto caben en `TOPE_LOTE_CARACTERES`; si no, los
/// reparte en orden en `<objetivo>:1`, `<objetivo>:2`, … Un hecho que por sí solo pasa del
/// tope queda en una parte propia.
fn partir<'a>(objetivo: String, hechos: Vec<&'a Hecho>) -> Vec<(String, Vec<&'a Hecho>)> {
    if hechos_en_texto(&hechos).chars().count() <= TOPE_LOTE_CARACTERES {
        return vec![(objetivo, hechos)];
    }
    let mut partes: Vec<Vec<&Hecho>> = Vec::new();
    let mut actual = Vec::new();
    let mut caracteres = 0;
    for hecho in hechos {
        let largo = hechos_en_texto(&[hecho]).chars().count();
        if !actual.is_empty() && caracteres + largo > TOPE_LOTE_CARACTERES {
            partes.push(std::mem::take(&mut actual));
            caracteres = 0;
        }
        actual.push(hecho);
        caracteres += largo;
    }
    partes.push(actual);
    partes
        .into_iter()
        .enumerate()
        .map(|(indice, parte)| (format!("{objetivo}:{}", indice + 1), parte))
        .collect()
}

/// Los hechos para un prompt, una línea por hecho: `- <fecha> [<tipo>] <titulo>: <texto>`.
pub fn hechos_en_texto(hechos: &[&Hecho]) -> String {
    let mut texto = String::new();
    for hecho in hechos {
        let cuerpo = hecho.texto.split_whitespace().collect::<Vec<_>>().join(" ");
        let _ = writeln!(texto, "- {} [{}] {}: {cuerpo}", hecho.fecha, hecho.tipo.nombre(), hecho.titulo);
    }
    texto
}

/// Aprueba la reconstrucción con un presupuesto de `tokens`. La fecha de aprobación se fija la
/// primera vez: el uso se cuenta desde ahí aunque se apruebe de nuevo. Reabre los trabajos que
/// se detuvieron por falta de presupuesto, encola lo que falte y devuelve cuántos trabajos
/// quedaron en la cola entre los reabiertos y los nuevos.
pub fn aprobar(
    indice: &Indice,
    proyecto: &ProyectoConfig,
    datos: &Path,
    tokens: u64,
    ahora: DateTime<Utc>,
) -> Result<usize> {
    let Some(mut plan) = cargar_plan(datos, &proyecto.slug)? else {
        bail!(
            "No hay una estimación de la reconstrucción de {}: usa --estimar primero.",
            proyecto.slug
        );
    };
    plan.aprobado_tokens = Some(tokens);
    plan.aprobado.get_or_insert(ahora);
    guardar_plan(datos, &plan)?;
    let reabiertos = indice.reabrir_con_error(&proyecto.slug, PRESUPUESTO_AGOTADO)?;
    Ok(reabiertos + avanzar(indice, proyecto, datos)?)
}

/// Máquina de fases de una reconstrucción aprobada: encola la lectura de cada lote sin hechos y,
/// con todos los lotes leídos, el armado de la primera fase que tenga objetivos sin su
/// manifiesto en `Hecho`. Con todas las fases hechas, marca el plan como terminado. Devuelve los
/// trabajos que encoló; no duplica los que siguen vivos.
///
/// Un objetivo cuyo trabajo quedó en error definitivo porque la respuesta del modelo no pasó la
/// validación ni con la corrección cuenta como resuelto («omitido»): no detiene la fase siguiente
/// ni el final del plan, y `progreso` lo informa. Cualquier otro error definitivo (el proveedor
/// caído, una sesión del CLI vencida, un tiempo agotado) sigue bloqueando la fase: omitirlo
/// vaciaría la corrida por una causa que no es del modelo. Se recupera con `reintentar`; uno
/// detenido por presupuesto, con el próximo `--aprobar`, que lo reabre.
pub fn avanzar(indice: &Indice, proyecto: &ProyectoConfig, datos: &Path) -> Result<usize> {
    let slug = &proyecto.slug;
    let Some(mut plan) = cargar_plan(datos, slug)? else {
        return Ok(0);
    };
    if plan.aprobado.is_none() || plan.terminado.is_some() {
        return Ok(0);
    }
    let omitidos_lectura = omitidos(indice, TipoTrabajo::ReconstruirLectura, slug)?;
    let sin_leer: Vec<&str> = plan
        .lotes
        .iter()
        .map(|lote| lote.id.as_str())
        .filter(|lote| !ruta_hechos(datos, slug, lote).is_file() && !omitidos_lectura.contains(*lote))
        .collect();
    if !sin_leer.is_empty() {
        return asegurar_todos(indice, TipoTrabajo::ReconstruirLectura, slug, &sin_leer);
    }
    let omitidos_armado = omitidos(indice, TipoTrabajo::ReconstruirArmado, slug)?;
    let hechos = cargar_hechos(datos, slug)?;
    for fase in FASES {
        let mut pendientes = Vec::new();
        for (objetivo, _) in objetivos_de_fase(fase, &hechos, proyecto) {
            if !omitidos_armado.contains(&objetivo) && !esta_armado(datos, slug, &objetivo)? {
                pendientes.push(objetivo);
            }
        }
        if !pendientes.is_empty() {
            let pendientes: Vec<&str> = pendientes.iter().map(String::as_str).collect();
            return asegurar_todos(indice, TipoTrabajo::ReconstruirArmado, slug, &pendientes);
        }
    }
    plan.terminado = Some(Utc::now());
    guardar_plan(datos, &plan)?;
    Ok(0)
}

/// Los objetivos de `tipo` que quedaron omitidos: su trabajo terminó en error definitivo porque
/// la respuesta del modelo no pasó la validación ni con la corrección. Los demás errores
/// definitivos no omiten: detienen el plan.
fn omitidos(indice: &Indice, tipo: TipoTrabajo, slug: &str) -> Result<HashSet<String>> {
    indice.objetivos_con_error_definitivo(tipo, slug, FALLO_VALIDACION)
}

/// Si el objetivo tiene su manifiesto en `Hecho`.
fn esta_armado(datos: &Path, slug: &str, objetivo: &str) -> Result<bool> {
    Ok(leer_manifiesto(datos, slug, objetivo)?
        .is_some_and(|manifiesto| manifiesto.estado == EstadoManifiesto::Hecho))
}

fn asegurar_todos(indice: &Indice, tipo: TipoTrabajo, slug: &str, objetivos: &[&str]) -> Result<usize> {
    let mut encolados = 0;
    for objetivo in objetivos {
        if indice.asegurar_trabajo(tipo, slug, objetivo)? {
            encolados += 1;
        }
    }
    Ok(encolados)
}

/// Resumen estructurado del avance de una reconstrucción aprobada para la interfaz web y CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EstadoReconstruccion {
    pub slug: String,
    pub terminada: bool,
    pub lotes_leidos: usize,
    pub lotes_totales: usize,
    pub objetivos_armados: usize,
    pub objetivos_totales: usize,
    pub tokens_usados: u64,
    pub presupuesto_tokens: u64,
    pub lotes_omitidos: Vec<String>,
    pub objetivos_omitidos: Vec<String>,
    pub omitidos: Vec<String>,
    pub detenidos: usize,
}

/// Estado estructurado de la reconstrucción aprobada de un proyecto, o `None` si no hay ninguna.
pub fn estado_estructurado(
    indice: &Indice,
    datos: &Path,
    slug: &str,
) -> Result<Option<EstadoReconstruccion>> {
    let Some(plan) = cargar_plan(datos, slug)? else {
        return Ok(None);
    };
    let (Some(aprobado), Some(tokens)) = (plan.aprobado, plan.aprobado_tokens) else {
        return Ok(None);
    };
    let omitidos_lectura = omitidos(indice, TipoTrabajo::ReconstruirLectura, slug)?;
    let lotes_omitidos: Vec<String> = plan
        .lotes
        .iter()
        .map(|lote| lote.id.clone())
        .filter(|lote| {
            omitidos_lectura.contains(lote.as_str()) && !ruta_hechos(datos, slug, lote).is_file()
        })
        .collect();
    let mut objetivos_omitidos = Vec::new();
    for objetivo in omitidos(indice, TipoTrabajo::ReconstruirArmado, slug)? {
        if !esta_armado(datos, slug, &objetivo)? {
            objetivos_omitidos.push(objetivo);
        }
    }
    objetivos_omitidos.sort();
    let omitidos: Vec<String> = lotes_omitidos
        .iter()
        .chain(objetivos_omitidos.iter())
        .cloned()
        .collect();

    let leidos = plan
        .lotes
        .iter()
        .filter(|lote| ruta_hechos(datos, slug, &lote.id).is_file())
        .count();
    let objetivos = indice.objetivos_de_trabajos(TipoTrabajo::ReconstruirArmado, slug)?;
    let mut armados = 0;
    for objetivo in &objetivos {
        if esta_armado(datos, slug, objetivo)? {
            armados += 1;
        }
    }
    let uso = indice.uso_reconstruccion(slug, aprobado)?;
    let terminada = plan.terminado.is_some();
    let detenidos = if terminada {
        0
    } else {
        indice.trabajos_de_reconstruccion_detenidos(slug, FALLO_VALIDACION, PRESUPUESTO_AGOTADO)?
    };

    Ok(Some(EstadoReconstruccion {
        slug: slug.to_owned(),
        terminada,
        lotes_leidos: leidos,
        lotes_totales: plan.lotes.len(),
        objetivos_armados: armados,
        objetivos_totales: objetivos.len(),
        tokens_usados: uso.tokens_entrada.saturating_add(uso.tokens_salida),
        presupuesto_tokens: tokens,
        lotes_omitidos,
        objetivos_omitidos,
        omitidos,
        detenidos,
    }))
}

/// Una línea con el avance de la reconstrucción aprobada, o `None` si no hay una. El armado
/// cuenta los objetivos encolados hasta ahora: los de cada fase se conocen al llegar a ella. Si
/// hay lotes u objetivos omitidos, los nombra y dice cómo reintentarlos. Si el plan sigue sin
/// terminar y hay trabajos detenidos en error por otra causa que la validación o el presupuesto,
/// dice cuántos son y cómo reintentarlos.
pub fn progreso(indice: &Indice, datos: &Path, slug: &str) -> Result<Option<String>> {
    let Some(estado) = estado_estructurado(indice, datos, slug)? else {
        return Ok(None);
    };
    let lotes_omitidos: Vec<&str> = estado.lotes_omitidos.iter().map(String::as_str).collect();
    let objetivos_omitidos: Vec<&str> =
        estado.objetivos_omitidos.iter().map(String::as_str).collect();
    let cantidad_omitidos = estado.omitidos.len();
    let detalle = (cantidad_omitidos > 0)
        .then(|| detalle_omitidos(&lotes_omitidos, &objetivos_omitidos));

    if estado.terminada {
        return Ok(Some(match detalle {
            None => format!("Reconstrucción {slug}: terminada"),
            Some(detalle) => format!(
                "Reconstrucción {slug}: terminada, con {cantidad_omitidos} {}: {detalle}. {COMO_REINTENTAR}",
                plural(cantidad_omitidos, "omitido", "omitidos"),
            ),
        }));
    }
    let mut linea = format!(
        "Reconstrucción {slug}: lectura {}/{} lotes, armado {}/{} objetivos, tokens {} de {}",
        estado.lotes_leidos,
        estado.lotes_totales,
        estado.objetivos_armados,
        estado.objetivos_totales,
        estado.tokens_usados,
        estado.presupuesto_tokens,
    );
    if let Some(detalle) = detalle {
        let _ = write!(linea, "; omitidos: {detalle}. {COMO_REINTENTAR}");
    }
    if estado.detenidos > 0 {
        let _ = write!(
            linea,
            "; detenida por {} {} en error: {REINTENTAR_TODOS}",
            estado.detenidos,
            plural(estado.detenidos, "trabajo", "trabajos"),
        );
    }
    Ok(Some(linea))
}

/// Cómo reintentar un lote u objetivo omitido: `reintentar` acepta el objetivo o el id del
/// trabajo.
const COMO_REINTENTAR: &str = "Para reintentarlos: alejandria reintentar <id>";

/// Cómo reanudar un plan detenido: `reintentar --todos` reabre todos los trabajos en error.
const REINTENTAR_TODOS: &str = "alejandria reintentar --todos";

/// Cuántos ids de omitidos nombra `progreso` antes de resumir el resto.
const MAX_OMITIDOS_NOMBRADOS: usize = 10;

/// «1 lote y 2 objetivos (L0001, componente:a, ficha)»: las cantidades y los ids, hasta
/// `MAX_OMITIDOS_NOMBRADOS`.
fn detalle_omitidos(lotes: &[&str], objetivos: &[&str]) -> String {
    let mut partes = Vec::new();
    if !lotes.is_empty() {
        partes.push(format!("{} {}", lotes.len(), plural(lotes.len(), "lote", "lotes")));
    }
    if !objetivos.is_empty() {
        partes.push(format!("{} {}", objetivos.len(), plural(objetivos.len(), "objetivo", "objetivos")));
    }
    let ids: Vec<&str> = lotes.iter().chain(objetivos).copied().collect();
    let mut nombrados = ids.iter().take(MAX_OMITIDOS_NOMBRADOS).copied().collect::<Vec<_>>().join(", ");
    if ids.len() > MAX_OMITIDOS_NOMBRADOS {
        let _ = write!(nombrados, " y {} más", ids.len() - MAX_OMITIDOS_NOMBRADOS);
    }
    format!("{} ({nombrados})", partes.join(" y "))
}

fn plural<'a>(cantidad: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if cantidad == 1 { singular } else { plural }
}
