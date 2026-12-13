//! Pasada de lectura: el modelo lee un lote del plan y devuelve hechos citados. Aquí se arma su
//! prompt y se validan los hechos contra las referencias del lote antes de guardarlos.

use std::collections::HashSet;

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::Value;

use super::{
    Contexto, FuenteNoDisponible, Hecho, TipoHecho, cargar_plan, guardar_hechos, materializar,
    ruta_hechos,
};
use crate::config::Idioma;
use crate::escriba::notario::{citas_en, contiene_marca_cita, quitar_envoltorio_codigo};
use crate::escriba::proveedor::Respuesta;
use crate::escriba::{Escriba, completar_validado, instrucciones, uso_vacio, validar_redaccion};
use crate::indice::Uso;
use crate::modelo::{EstadoDecision, EstadoIdea};
use crate::proyectos::ProyectoConfig;

/// Máximo de hechos que puede devolver la lectura de un lote.
pub const MAX_HECHOS_POR_LOTE: usize = 80;
const MAX_CARACTERES_TITULO: usize = 120;

#[derive(Deserialize)]
struct RespuestaLectura {
    hechos: Vec<HechoPropuesto>,
}

/// Un hecho tal como lo propone el modelo, antes de validarlo.
#[derive(Deserialize)]
struct HechoPropuesto {
    fecha: String,
    tipo: TipoHecho,
    titulo: String,
    texto: String,
    #[serde(default)]
    componentes: Vec<String>,
    #[serde(default)]
    estado_idea: Option<EstadoIdea>,
    #[serde(default)]
    estado_decision: Option<EstadoDecision>,
}

impl Escriba {
    /// Lee el lote `lote` del plan: le da al modelo el material de cada una de sus fuentes, valida
    /// los hechos que devuelve contra las referencias de ese material y los guarda en
    /// `hechos/<lote>.json`.
    pub(crate) fn leer_lote(
        &self,
        proyecto: &ProyectoConfig,
        lote: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        // Si un intento anterior alcanzó a guardar los hechos, no se paga otra lectura.
        if ruta_hechos(&self.datos, &proyecto.slug, lote).is_file() {
            return Ok(uso_vacio());
        }
        let plan = cargar_plan(&self.datos, &proyecto.slug)?
            .with_context(|| format!("no hay un plan de reconstrucción de {}", proyecto.slug))?;
        let Some(fuentes) = plan
            .lotes
            .iter()
            .find(|candidato| candidato.id == lote)
            .map(|encontrado| &encontrado.fuentes)
        else {
            bail!("el plan de reconstrucción de {} no tiene el lote {lote}", proyecto.slug);
        };
        let contexto = Contexto {
            indice: &self.indice,
            biblioteca: self.biblioteca.raiz(),
            proyecto,
        };
        let mut material = Vec::new();
        let mut referencias = HashSet::new();
        let mut disponibles = 0;
        for fuente in fuentes {
            match materializar(fuente, &contexto) {
                Ok((texto, suyas)) => {
                    material.push(texto);
                    referencias.extend(suyas);
                    disponibles += 1;
                }
                // Una fuente que desapareció después del plan (un `reindexar`, una copia borrada,
                // un historial reescrito) no hace fallar el lote: se avisa y sus referencias no
                // se pueden citar.
                Err(error) if error.is::<FuenteNoDisponible>() => {
                    tracing::warn!(
                        proyecto = %proyecto.slug,
                        %lote,
                        fuente = %fuente.clave,
                        "Se salta una fuente del lote: {error:#}"
                    );
                    material.push(format!("fuente no disponible: {}\n", fuente.clave));
                }
                Err(error) => return Err(error),
            }
        }
        ensure!(disponibles > 0, "ninguna fuente del lote {lote} está disponible");
        let idioma = self.idioma_actual();
        let instrucciones =
            prompt_lectura(idioma, &proyecto.componentes, &material.join("\n"));
        let (hechos, uso) = completar_validado(
            &instrucciones,
            instrucciones::cierre_correccion_cambio(idioma),
            completar,
            |texto| validar_hechos(texto, &referencias, &proyecto.componentes, lote),
        )?;
        guardar_hechos(&self.datos, &proyecto.slug, lote, &hechos)?;
        Ok(uso)
    }
}

/// El prompt de la lectura de un lote: la instrucción, la lista de componentes del proyecto y el
/// material.
fn prompt_lectura(idioma: Idioma, componentes: &[String], material: &str) -> String {
    format!(
        "{}\n\nComponentes del proyecto:\n{}\n\nMaterial del lote:\n{material}",
        instrucciones::lectura(idioma),
        Value::from(componentes.to_vec()),
    )
}

/// Caracteres fijos de cada prompt de lectura del proyecto: todo lo que no es el material del
/// lote (la instrucción `LECTURA` y la lista de componentes). La estimación los suma a cada lote.
pub fn sobrecosto_lectura(proyecto: &ProyectoConfig) -> usize {
    prompt_lectura(Idioma::Es, &proyecto.componentes, "").chars().count()
}

/// Valida la respuesta de la lectura del lote `lote` y devuelve sus hechos. Cada hecho necesita
/// una fecha válida, un título breve de una línea sin citas, un texto que cumpla la regla del
/// notario con `refs` y cite al menos una de ellas (sus `fuentes`), componentes de la lista y, si
/// es una idea o una decisión, su estado.
pub fn validar_hechos(
    texto: &str,
    refs: &HashSet<String>,
    componentes: &[String],
    lote: &str,
) -> Result<Vec<Hecho>> {
    let respuesta: RespuestaLectura = serde_json::from_str(quitar_envoltorio_codigo(texto))
        .context("la respuesta del proveedor no es un JSON de hechos válido")?;
    let cantidad = respuesta.hechos.len();
    ensure!(cantidad >= 1, "la respuesta no trae ningún hecho");
    ensure!(
        cantidad <= MAX_HECHOS_POR_LOTE,
        "la respuesta trae {cantidad} hechos y el máximo es {MAX_HECHOS_POR_LOTE}"
    );
    respuesta
        .hechos
        .into_iter()
        .enumerate()
        .map(|(indice, propuesto)| validar_hecho(indice + 1, propuesto, refs, componentes, lote))
        .collect()
}

fn validar_hecho(
    numero: usize,
    propuesto: HechoPropuesto,
    refs: &HashSet<String>,
    componentes: &[String],
    lote: &str,
) -> Result<Hecho> {
    let fecha = NaiveDate::parse_from_str(&propuesto.fecha, "%Y-%m-%d")
        .with_context(|| format!("el hecho {numero} tiene una fecha inválida: {}", propuesto.fecha))?;
    let cual = format!("hecho {numero}");
    validar_titulo(&propuesto.titulo, &cual)?;
    validar_redaccion(&propuesto.texto, refs)
        .map_err(|error| anyhow!("el texto del hecho {numero}: {error}"))?;
    let fuentes: Vec<String> = citas_en(&propuesto.texto, refs).into_iter().collect();
    ensure!(!fuentes.is_empty(), "el hecho {numero} no cita ninguna referencia del lote");
    validar_componentes(&propuesto.componentes, componentes, &cual)?;
    ensure!(
        propuesto.tipo != TipoHecho::Idea || propuesto.estado_idea.is_some(),
        "el hecho {numero} es una idea y le falta estado_idea"
    );
    ensure!(
        propuesto.tipo != TipoHecho::Decision || propuesto.estado_decision.is_some(),
        "el hecho {numero} es una decisión y le falta estado_decision"
    );
    Ok(Hecho {
        lote: lote.to_owned(),
        fecha,
        tipo: propuesto.tipo,
        titulo: propuesto.titulo,
        texto: propuesto.texto,
        componentes: propuesto.componentes,
        estado_idea: propuesto.estado_idea,
        estado_decision: propuesto.estado_decision,
        fuentes,
    })
}

/// Un título breve de una línea, sin citas. `cual` nombra lo que se valida («hecho 3»).
pub(super) fn validar_titulo(titulo: &str, cual: &str) -> Result<()> {
    ensure!(!titulo.trim().is_empty(), "el título del {cual} está vacío");
    ensure!(
        !titulo.contains(['\n', '\r']),
        "el título del {cual} debe ocupar una sola línea"
    );
    ensure!(
        !contiene_marca_cita(titulo),
        "el título del {cual} no puede incluir marcas de cita"
    );
    ensure!(
        titulo.chars().count() <= MAX_CARACTERES_TITULO,
        "el título del {cual} supera los {MAX_CARACTERES_TITULO} caracteres"
    );
    Ok(())
}

/// Que `propuestos` salga solo de `componentes`; el error nombra los ajenos y los válidos.
pub(super) fn validar_componentes(
    propuestos: &[String],
    componentes: &[String],
    cual: &str,
) -> Result<()> {
    let ajenos: Vec<&str> = propuestos
        .iter()
        .filter(|componente| !componentes.contains(componente))
        .map(String::as_str)
        .collect();
    if !ajenos.is_empty() {
        let validos = if componentes.is_empty() {
            "ninguno".to_owned()
        } else {
            componentes.join(", ")
        };
        bail!(
            "el {cual} usa componentes que no están en la lista: {}; los válidos son: {validos}",
            ajenos.join(", ")
        );
    }
    Ok(())
}
