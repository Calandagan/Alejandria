//! Ideas y decisiones reconstruidas: el modelo agrupa en ideas y decisiones, con su estado, los
//! hechos `idea` y `decision` de un grupo. Cada una se valida contra las referencias de esos
//! hechos antes de guardarse en la biblioteca y en el índice.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;

use super::armado::{fuentes_de, hechos_del_objetivo};
use super::lectura::{MAX_HECHOS_POR_LOTE, validar_componentes, validar_titulo};
use super::{
    EstadoManifiesto, Fase, Manifiesto, cargar_hechos, esta_armado, guardar_manifiesto,
    hechos_en_texto, leer_manifiesto,
};
use crate::escriba::notario::{citas_en, quitar_envoltorio_codigo, validar_redaccion};
use crate::escriba::proveedor::Respuesta;
use crate::escriba::{Escriba, completar_validado, instrucciones, uso_vacio};
use crate::indice::Uso;
use crate::modelo::{Decision, EstadoDecision, EstadoIdea, Idea, Origen};
use crate::proyectos::ProyectoConfig;
use crate::servicio::herramientas::{doc_de_decision, doc_de_idea};

#[derive(Deserialize)]
struct RespuestaIdeas {
    ideas: Vec<IdeaPropuesta>,
}

/// Una idea tal como la propone el modelo, antes de validarla.
#[derive(Deserialize)]
struct IdeaPropuesta {
    titulo: String,
    estado: String,
    #[serde(default)]
    componentes: Vec<String>,
    fecha: String,
    que_es: String,
    por_que_se_detuvo: String,
    que_falta: String,
}

#[derive(Deserialize)]
struct RespuestaDecisiones {
    decisiones: Vec<DecisionPropuesta>,
}

/// Una decisión tal como la propone el modelo, antes de validarla.
#[derive(Deserialize)]
struct DecisionPropuesta {
    titulo: String,
    estado: String,
    #[serde(default)]
    componentes: Vec<String>,
    fecha: String,
    texto: String,
}

/// Una idea o una decisión de la respuesta ya validada; `E` es su estado.
struct Validada<E> {
    titulo: String,
    estado: E,
    componentes: Vec<String>,
    fecha: NaiveDate,
    /// El cuerpo tal como se guarda.
    cuerpo: String,
    /// Las referencias que citan sus textos, ordenadas.
    fuentes: Vec<String>,
}

/// Lo que el modelo recibe para armar un objetivo `ideas:` o `decisiones:`.
struct Entrada {
    /// El grupo del objetivo, sin el número de parte.
    grupo: String,
    prompt: String,
    /// Las referencias que pueden citar los textos: las `fuentes` de los hechos del objetivo.
    refs: HashSet<String>,
}

impl Escriba {
    /// Arma las ideas del objetivo `ideas:<grupo>` (o `ideas:<grupo>:<p>`): el modelo agrupa en
    /// ideas los hechos que `objetivos_de_fase` le asigna y cada idea se valida contra las
    /// referencias de esos hechos. Lo que un intento anterior alcanzó a escribir y la respuesta
    /// nueva ya no trae se borra antes de escribir.
    pub(crate) fn armar_ideas(
        &self,
        proyecto: &ProyectoConfig,
        objetivo: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        // Si un intento anterior alcanzó a terminar el objetivo, no se paga otra respuesta.
        if esta_armado(&self.datos, &proyecto.slug, objetivo)? {
            return Ok(uso_vacio());
        }
        let idioma = self.idioma_actual();
        let entrada = self.entrada_del_grupo(
            proyecto,
            objetivo,
            "ideas",
            instrucciones::ideas(idioma),
        )?;
        let (validadas, uso) = completar_validado(
            &entrada.prompt,
            instrucciones::cierre_correccion_cambio(idioma),
            completar,
            |texto| validar_ideas(texto, &entrada.refs, &proyecto.componentes),
        )?;
        let ideas: Vec<(Idea, String)> = validadas
            .into_iter()
            .map(|validada| {
                let fecha = a_mediodia(validada.fecha);
                let idea = Idea {
                    id: id_idea(&proyecto.slug, &entrada.grupo, &validada.titulo),
                    proyecto: proyecto.slug.clone(),
                    titulo: validada.titulo,
                    estado: validada.estado,
                    componentes: validada.componentes,
                    fecha,
                    actualizada: fecha,
                    origen: Origen::Reconstruido,
                    fuentes: validada.fuentes,
                    revisada: false,
                };
                (idea, validada.cuerpo)
            })
            .collect();

        let autor = self.proveedor.nombre();
        // Si el usuario ya revisó una idea con ese mismo id (por ejemplo, sobrevivió a `--rehacer`),
        // se conserva intacta y no se sobrescribe ni se borra al reintentar el objetivo.
        let mut revisadas = HashSet::new();
        for (idea, _) in &ideas {
            if let Ok((existente, _)) = self.biblioteca.leer_idea(&proyecto.slug, &idea.id)
                && existente.revisada
            {
                revisadas.insert(idea.id.clone());
            }
        }
        let escritos: Vec<String> = ideas
            .iter()
            .filter(|(idea, _)| !revisadas.contains(&idea.id))
            .map(|(idea, _)| idea.id.clone())
            .collect();
        self.iniciar_escritura(proyecto, objetivo, &escritos, |id| {
            if self
                .biblioteca
                .leer_idea(&proyecto.slug, id)
                .is_ok_and(|(existente, _)| existente.revisada)
            {
                return Ok(false);
            }
            self.biblioteca.borrar_idea(&proyecto.slug, id, &autor)?;
            Ok(true)
        })?;
        for (idea, cuerpo) in &ideas {
            if revisadas.contains(&idea.id) {
                continue;
            }
            self.biblioteca.guardar_idea(idea, cuerpo, &autor)?;
            self.indice.indexar(&doc_de_idea(idea, cuerpo))?;
        }
        self.cerrar_objetivo(proyecto, objetivo.to_owned(), escritos)?;
        Ok(uso)
    }

    /// Arma las decisiones del objetivo `decisiones:<grupo>` (o `decisiones:<grupo>:<p>`), igual
    /// que `armar_ideas` arma las ideas.
    pub(crate) fn armar_decisiones(
        &self,
        proyecto: &ProyectoConfig,
        objetivo: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        if esta_armado(&self.datos, &proyecto.slug, objetivo)? {
            return Ok(uso_vacio());
        }
        let idioma = self.idioma_actual();
        let entrada = self.entrada_del_grupo(
            proyecto,
            objetivo,
            "decisiones",
            instrucciones::decisiones(idioma),
        )?;
        let (validadas, uso) = completar_validado(
            &entrada.prompt,
            instrucciones::cierre_correccion_cambio(idioma),
            completar,
            |texto| validar_decisiones(texto, &entrada.refs, &proyecto.componentes),
        )?;
        let decisiones: Vec<(Decision, String)> = validadas
            .into_iter()
            .map(|validada| {
                let fecha = a_mediodia(validada.fecha);
                let decision = Decision {
                    id: id_decision(&proyecto.slug, &entrada.grupo, &validada.titulo),
                    proyecto: proyecto.slug.clone(),
                    titulo: validada.titulo,
                    estado: validada.estado,
                    componentes: validada.componentes,
                    fecha,
                    actualizada: fecha,
                    origen: Origen::Reconstruido,
                    fuentes: validada.fuentes,
                    revisada: false,
                };
                (decision, validada.cuerpo)
            })
            .collect();

        let autor = self.proveedor.nombre();
        let mut revisadas = HashSet::new();
        for (decision, _) in &decisiones {
            if let Ok((existente, _)) = self.biblioteca.leer_decision(&proyecto.slug, &decision.id)
                && existente.revisada
            {
                revisadas.insert(decision.id.clone());
            }
        }
        let escritos: Vec<String> = decisiones
            .iter()
            .filter(|(decision, _)| !revisadas.contains(&decision.id))
            .map(|(decision, _)| decision.id.clone())
            .collect();
        self.iniciar_escritura(proyecto, objetivo, &escritos, |id| {
            if self
                .biblioteca
                .leer_decision(&proyecto.slug, id)
                .is_ok_and(|(existente, _)| existente.revisada)
            {
                return Ok(false);
            }
            self.biblioteca.borrar_decision(&proyecto.slug, id, &autor)?;
            Ok(true)
        })?;
        for (decision, cuerpo) in &decisiones {
            if revisadas.contains(&decision.id) {
                continue;
            }
            self.biblioteca.guardar_decision(decision, cuerpo, &autor)?;
            self.indice.indexar(&doc_de_decision(decision, cuerpo))?;
        }
        self.cerrar_objetivo(proyecto, objetivo.to_owned(), escritos)?;
        Ok(uso)
    }

    /// El grupo, el prompt y las referencias del objetivo `<prefijo>:<grupo>[:<p>]`, con los
    /// hechos que `objetivos_de_fase` le asigna.
    fn entrada_del_grupo(
        &self,
        proyecto: &ProyectoConfig,
        objetivo: &str,
        prefijo: &str,
        instruccion: &str,
    ) -> Result<Entrada> {
        let grupo = grupo_del_objetivo(objetivo, prefijo)?;
        let hechos = cargar_hechos(&self.datos, &proyecto.slug)?;
        let suyos = hechos_del_objetivo(Fase::IdeasYDecisiones, objetivo, &hechos, proyecto)
            .with_context(|| format!("el objetivo {objetivo} no tiene hechos para armar sus {prefijo}"))?;
        let prompt = format!(
            "{instruccion}\n\nProyecto: {}\nGrupo: {grupo}\n\nComponentes del proyecto:\n{}\n\nHechos del grupo:\n{}",
            proyecto.nombre,
            serde_json::to_string(&proyecto.componentes)?,
            hechos_en_texto(&suyos),
        );
        Ok(Entrada {
            grupo: grupo.to_owned(),
            prompt,
            refs: fuentes_de(&suyos),
        })
    }

    /// Deja listo el objetivo para escribir `escritos`: lo que el manifiesto de un intento
    /// anterior dejó escrito y la respuesta nueva no trae sale de la biblioteca (con `borrar`) y
    /// del índice, y el manifiesto queda `EnProgreso` con los ids nuevos. Lo que se vuelve a
    /// escribir no se borra: la escritura lo reemplaza.
    fn iniciar_escritura(
        &self,
        proyecto: &ProyectoConfig,
        objetivo: &str,
        escritos: &[String],
        borrar: impl Fn(&str) -> Result<bool>,
    ) -> Result<()> {
        if let Some(anterior) = leer_manifiesto(&self.datos, &proyecto.slug, objetivo)? {
            for id in anterior.escritos.iter().filter(|id| !escritos.contains(id)) {
                if borrar(id)? {
                    self.indice.borrar_documento(id)?;
                }
            }
        }
        let en_progreso = Manifiesto {
            objetivo: objetivo.to_owned(),
            estado: EstadoManifiesto::EnProgreso,
            escritos: escritos.to_vec(),
        };
        guardar_manifiesto(&self.datos, &proyecto.slug, &en_progreso)
    }
}

/// Id de la idea `titulo` del `grupo` del proyecto `slug`: `I-` y los 8 dígitos hexadecimales del
/// FNV-1a de 32 bits de `<slug>:<grupo>:<título normalizado>`.
pub fn id_idea(slug: &str, grupo: &str, titulo: &str) -> String {
    format!("I-{:08x}", fnv1a_32(&clave(slug, grupo, titulo)))
}

/// Id de la decisión `titulo` del `grupo` del proyecto `slug`; como `id_idea`, con `D-`.
pub fn id_decision(slug: &str, grupo: &str, titulo: &str) -> String {
    format!("D-{:08x}", fnv1a_32(&clave(slug, grupo, titulo)))
}

fn clave(slug: &str, grupo: &str, titulo: &str) -> String {
    format!("{slug}:{grupo}:{}", titulo_normalizado(titulo))
}

/// El título en minúsculas, sin espacios al borde y con los espacios internos colapsados.
fn titulo_normalizado(titulo: &str) -> String {
    titulo.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// FNV-1a de 32 bits sobre los bytes UTF-8.
fn fnv1a_32(texto: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in texto.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// El grupo de un objetivo `<prefijo>:<grupo>` o `<prefijo>:<grupo>:<p>`, con `p` numérico.
fn grupo_del_objetivo<'a>(objetivo: &'a str, prefijo: &str) -> Result<&'a str> {
    let resto = objetivo
        .strip_prefix(prefijo)
        .and_then(|resto| resto.strip_prefix(':'))
        .filter(|resto| !resto.is_empty())
        .with_context(|| format!("objetivo de {prefijo} inválido: {objetivo}"))?;
    Ok(match resto.rsplit_once(':') {
        Some((grupo, parte))
            if !grupo.is_empty() && !parte.is_empty() && parte.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            grupo
        }
        _ => resto,
    })
}

/// Las 12:00 UTC de `fecha`.
fn a_mediodia(fecha: NaiveDate) -> DateTime<Utc> {
    fecha
        .and_hms_opt(12, 0, 0)
        .expect("las 12:00 existen en cualquier fecha")
        .and_utc()
}

/// Valida la respuesta del armado de ideas y devuelve sus ideas: entre 1 y `MAX_HECHOS_POR_LOTE`,
/// cada una con un título breve de una línea sin citas y distinto del de las demás, una fecha
/// válida, un estado conocido, componentes de la lista y sus tres textos conforme a la regla del
/// notario con `refs`, citando cada uno al menos una de ellas.
fn validar_ideas(
    texto: &str,
    refs: &HashSet<String>,
    componentes: &[String],
) -> Result<Vec<Validada<EstadoIdea>>> {
    let respuesta: RespuestaIdeas = serde_json::from_str(quitar_envoltorio_codigo(texto))
        .context("la respuesta del proveedor no es un JSON de ideas válido")?;
    validar_lista(respuesta.ideas, "ideas", |cual, propuesta| {
        validar_idea(cual, propuesta, refs, componentes)
    })
}

/// Como `validar_ideas`, para las decisiones: un solo texto y el estado `vigente` o `descartada`.
fn validar_decisiones(
    texto: &str,
    refs: &HashSet<String>,
    componentes: &[String],
) -> Result<Vec<Validada<EstadoDecision>>> {
    let respuesta: RespuestaDecisiones = serde_json::from_str(quitar_envoltorio_codigo(texto))
        .context("la respuesta del proveedor no es un JSON de decisiones válido")?;
    validar_lista(respuesta.decisiones, "decisiones", |cual, propuesta| {
        validar_decision(cual, propuesta, refs, componentes)
    })
}

/// Valida cada elemento de la lista `plural` de la respuesta con `validar`, que recibe cómo
/// nombrar al elemento en los errores. Pide entre 1 y `MAX_HECHOS_POR_LOTE` elementos y que dos
/// no tengan el mismo título normalizado, porque tendrían el mismo id.
fn validar_lista<P, E>(
    propuestas: Vec<P>,
    plural: &str,
    validar: impl Fn(&str, P) -> Result<Validada<E>>,
) -> Result<Vec<Validada<E>>> {
    let cantidad = propuestas.len();
    ensure!(cantidad >= 1, "la respuesta no trae ningún elemento en «{plural}»");
    ensure!(
        cantidad <= MAX_HECHOS_POR_LOTE,
        "la respuesta trae {cantidad} elementos en «{plural}» y el máximo es {MAX_HECHOS_POR_LOTE}"
    );
    let mut validadas: Vec<Validada<E>> = Vec::with_capacity(cantidad);
    let mut vistos: HashMap<String, usize> = HashMap::new();
    for (indice, propuesta) in propuestas.into_iter().enumerate() {
        let numero = indice + 1;
        let validada = validar(&format!("elemento {numero} de «{plural}»"), propuesta)?;
        if let Some(previo) = vistos.insert(titulo_normalizado(&validada.titulo), numero) {
            bail!(
                "el título «{}» se repite en los elementos {previo} y {numero} de «{plural}»; \
                 únelos en un solo elemento",
                validadas[previo - 1].titulo
            );
        }
        validadas.push(validada);
    }
    Ok(validadas)
}

fn validar_idea(
    cual: &str,
    propuesta: IdeaPropuesta,
    refs: &HashSet<String>,
    componentes: &[String],
) -> Result<Validada<EstadoIdea>> {
    let fecha = validar_cabecera(
        cual,
        &propuesta.titulo,
        &propuesta.fecha,
        &propuesta.componentes,
        componentes,
    )?;
    let estado = match propuesta.estado.as_str() {
        "hecha" => EstadoIdea::Hecha,
        "a_medias" => EstadoIdea::AMedias,
        "abandonada" => EstadoIdea::Abandonada,
        "enterrada" => EstadoIdea::Enterrada,
        otro => bail!(
            "el {cual} tiene un estado inválido: «{otro}»; los válidos son: hecha, a_medias, abandonada, enterrada"
        ),
    };
    let (que_es, mut fuentes) = validar_texto(cual, "que_es", &propuesta.que_es, refs)?;
    let (por_que_se_detuvo, citas) =
        validar_texto(cual, "por_que_se_detuvo", &propuesta.por_que_se_detuvo, refs)?;
    fuentes.extend(citas);
    let (que_falta, citas) = validar_texto(cual, "que_falta", &propuesta.que_falta, refs)?;
    fuentes.extend(citas);
    Ok(Validada {
        titulo: propuesta.titulo.trim().to_owned(),
        estado,
        componentes: propuesta.componentes,
        fecha,
        cuerpo: format!(
            "## Qué es\n\n{que_es}\n\n## Por qué se detuvo\n\n{por_que_se_detuvo}\n\n## Qué falta\n\n{que_falta}"
        ),
        fuentes: fuentes.into_iter().collect(),
    })
}

fn validar_decision(
    cual: &str,
    propuesta: DecisionPropuesta,
    refs: &HashSet<String>,
    componentes: &[String],
) -> Result<Validada<EstadoDecision>> {
    let fecha = validar_cabecera(
        cual,
        &propuesta.titulo,
        &propuesta.fecha,
        &propuesta.componentes,
        componentes,
    )?;
    let estado = match propuesta.estado.as_str() {
        "vigente" => EstadoDecision::Vigente,
        "descartada" => EstadoDecision::Descartada,
        otro => bail!(
            "el {cual} tiene un estado inválido: «{otro}»; los válidos son: vigente, descartada"
        ),
    };
    let (texto, fuentes) = validar_texto(cual, "texto", &propuesta.texto, refs)?;
    Ok(Validada {
        titulo: propuesta.titulo.trim().to_owned(),
        estado,
        componentes: propuesta.componentes,
        fecha,
        cuerpo: texto,
        fuentes: fuentes.into_iter().collect(),
    })
}

/// Lo que ideas y decisiones comparten: un título breve de una línea sin citas, una fecha válida
/// y componentes de la lista del proyecto. Devuelve la fecha.
fn validar_cabecera(
    cual: &str,
    titulo: &str,
    fecha: &str,
    propuestos: &[String],
    componentes: &[String],
) -> Result<NaiveDate> {
    let fecha = NaiveDate::parse_from_str(fecha, "%Y-%m-%d")
        .with_context(|| format!("el {cual} tiene una fecha inválida: {fecha}"))?;
    validar_titulo(titulo, cual)?;
    validar_componentes(propuestos, componentes, cual)?;
    Ok(fecha)
}

/// Un texto de la respuesta: cumple la regla del notario con `refs` y cita al menos una de ellas.
/// Devuelve el texto sin espacios al borde y las referencias que cita. `campo` nombra el texto en
/// los errores.
fn validar_texto(
    cual: &str,
    campo: &str,
    texto: &str,
    refs: &HashSet<String>,
) -> Result<(String, BTreeSet<String>)> {
    let texto = texto.trim();
    validar_redaccion(texto, refs).map_err(|error| anyhow!("el campo {campo} del {cual}: {error}"))?;
    let citas = citas_en(texto, refs);
    ensure!(
        !citas.is_empty(),
        "el campo {campo} del {cual} no cita ninguna referencia de sus hechos"
    );
    Ok((texto.to_owned(), citas))
}
