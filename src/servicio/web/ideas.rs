use std::sync::Arc;

use anyhow::Result;
use askama::Template;
use axum::extract::rejection::FormRejection;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::documento::{huella, serializar};
use crate::modelo::{Decision, EstadoDecision, EstadoIdea, Idea};
use crate::servicio::herramientas::{Estado, doc_de_idea, origen_texto};

use super::comun::{
    AUTOR_WEB, FormularioRevision, en_bloqueante, error_interno, huella_enviada, no_encontrado,
    origen_local, pagina_error, proyecto_registrado, renderizar, segmento_valido, volver_a,
};
use super::entrada::{FuenteVista, fuente_vista};

/// Los estados de una idea en el orden en que el tablero los muestra.
const ESTADOS_IDEA: [EstadoIdea; 4] = [
    EstadoIdea::Hecha,
    EstadoIdea::AMedias,
    EstadoIdea::Abandonada,
    EstadoIdea::Enterrada,
];

/// `(valor del formulario, etiqueta)` de un estado de idea. El valor es el nombre con que el
/// modelo guarda el estado, para que el formulario se lea con `serde` sin traducción.
fn textos_idea(estado: EstadoIdea) -> (&'static str, &'static str) {
    match estado {
        EstadoIdea::Hecha => ("hecha", "Hecha"),
        EstadoIdea::AMedias => ("a_medias", "A medias"),
        EstadoIdea::Abandonada => ("abandonada", "Abandonada"),
        EstadoIdea::Enterrada => ("enterrada", "Enterrada"),
    }
}

fn texto_revision(revisada: bool) -> &'static str {
    if revisada { "revisada" } else { "sin revisar" }
}

fn fecha_corta(fecha: DateTime<Utc>) -> String {
    fecha.format("%Y-%m-%d").to_string()
}

fn componentes_en_texto(componentes: &[String]) -> String {
    if componentes.is_empty() {
        "ninguno".into()
    } else {
        componentes.join(", ")
    }
}

struct IdeaVista {
    id: String,
    titulo: String,
    revision: &'static str,
}

struct GrupoIdeas {
    clave: String,
    etiqueta: &'static str,
    ideas: Vec<IdeaVista>,
}

#[derive(Template)]
#[template(path = "ideas.html")]
struct TableroTemplate {
    titulo: String,
    slug: String,
    nombre: String,
    grupos: Vec<GrupoIdeas>,
}

struct OpcionEstado {
    valor: &'static str,
    etiqueta: &'static str,
    actual: bool,
}

#[derive(Template)]
#[template(path = "idea.html")]
struct IdeaTemplate {
    titulo: String,
    slug: String,
    id: String,
    estado: &'static str,
    opciones: Vec<OpcionEstado>,
    revisada: bool,
    revision: &'static str,
    /// Huella de la idea (encabezado y texto) tal como se leyó para esta página; el botón de
    /// revisar la devuelve.
    huella: String,
    origen: &'static str,
    componentes: String,
    fecha: String,
    actualizada: String,
    cuerpo: String,
    fuentes: Vec<FuenteVista>,
}

/// Huella de la idea como está guardada: encabezado y texto. Cambia si cambia cualquiera de los dos.
fn huella_de_idea(idea: &Idea, cuerpo: &str) -> Result<String> {
    Ok(huella(&serializar(idea, cuerpo)?))
}

struct DecisionVista {
    id: String,
    titulo: String,
    revision: &'static str,
    origen: &'static str,
    componentes: String,
    actualizada: String,
    cuerpo: String,
    fuentes: Vec<FuenteVista>,
}

struct GrupoDecisiones {
    clave: &'static str,
    etiqueta: &'static str,
    decisiones: Vec<DecisionVista>,
}

#[derive(Template)]
#[template(path = "decisiones.html")]
struct DecisionesTemplate {
    titulo: String,
    slug: String,
    nombre: String,
    grupos: Vec<GrupoDecisiones>,
}

/// Lo más reciente primero; a igual fecha, por id.
fn ordenar_ideas(ideas: &mut [(Idea, String)]) {
    ideas.sort_by(|a, b| b.0.actualizada.cmp(&a.0.actualizada).then_with(|| a.0.id.cmp(&b.0.id)));
}

/// `GET /p/{slug}/ideas`: una sección por estado, con su cantidad.
pub(super) async fn tablero(State(estado): State<Arc<Estado>>, Path(slug): Path<String>) -> Response {
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
    let datos = en_bloqueante(move || {
        let Some(proyecto) = proyecto_registrado(&estado, &slug)? else {
            return Ok(None);
        };
        let mut ideas = estado.biblioteca.listar_ideas(&proyecto.slug)?;
        ordenar_ideas(&mut ideas);
        Ok(Some((proyecto.nombre, proyecto.slug, ideas)))
    })
    .await;
    let (nombre, slug, ideas) = match datos {
        Ok(Some(datos)) => datos,
        Ok(None) => return no_encontrado().await,
        Err(error) => return error_interno("tablero de ideas", error),
    };
    let grupos = ESTADOS_IDEA
        .iter()
        .map(|&estado| {
            let (valor, etiqueta) = textos_idea(estado);
            GrupoIdeas {
                clave: valor.replace('_', "-"),
                etiqueta,
                ideas: ideas
                    .iter()
                    .filter(|(idea, _)| idea.estado == estado)
                    .map(|(idea, _)| IdeaVista {
                        id: idea.id.clone(),
                        titulo: idea.titulo.clone(),
                        revision: texto_revision(idea.revisada),
                    })
                    .collect(),
            }
        })
        .collect();
    renderizar(TableroTemplate {
        titulo: format!("Ideas de {nombre}"),
        slug,
        nombre,
        grupos,
    })
}

/// La idea `id` del proyecto con su texto, o `None` si el proyecto o la idea no existen.
/// Se busca entre las ideas del proyecto: un id raro es "no encontrada", nunca un error.
fn buscar_idea(estado: &Estado, slug: &str, id: &str) -> Result<Option<(String, Idea, String)>> {
    let Some(proyecto) = proyecto_registrado(estado, slug)? else {
        return Ok(None);
    };
    let idea = estado
        .biblioteca
        .listar_ideas(&proyecto.slug)?
        .into_iter()
        .find(|(idea, _)| idea.id == id);
    Ok(idea.map(|(idea, cuerpo)| (proyecto.nombre, idea, cuerpo)))
}

/// `GET /p/{slug}/idea/{id}`: el detalle, con los formularios para el estado y la revisión.
pub(super) async fn detalle(
    State(estado): State<Arc<Estado>>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    if !segmento_valido(&slug) || !segmento_valido(&id) {
        return no_encontrado().await;
    }
    let slug_buscado = slug.clone();
    let datos = en_bloqueante(move || {
        let Some((nombre, idea, cuerpo)) = buscar_idea(&estado, &slug_buscado, &id)? else {
            return Ok(None);
        };
        let huella = huella_de_idea(&idea, &cuerpo)?;
        Ok(Some((nombre, idea, cuerpo, huella)))
    })
    .await;
    let (_, idea, cuerpo, huella) = match datos {
        Ok(Some(datos)) => datos,
        Ok(None) => return no_encontrado().await,
        Err(error) => return error_interno("detalle de una idea", error),
    };
    renderizar(IdeaTemplate {
        titulo: idea.titulo.clone(),
        slug,
        estado: textos_idea(idea.estado).1,
        opciones: ESTADOS_IDEA
            .iter()
            .map(|&estado| {
                let (valor, etiqueta) = textos_idea(estado);
                OpcionEstado { valor, etiqueta, actual: estado == idea.estado }
            })
            .collect(),
        revisada: idea.revisada,
        revision: if idea.revisada { "Revisada" } else { "Sin revisar" },
        huella,
        origen: origen_texto(&idea.origen),
        componentes: componentes_en_texto(&idea.componentes),
        fecha: fecha_corta(idea.fecha),
        actualizada: fecha_corta(idea.actualizada),
        cuerpo,
        fuentes: idea.fuentes.iter().map(|fuente| fuente_vista(fuente)).collect(),
        id: idea.id,
    })
}

#[derive(Deserialize)]
pub(super) struct FormularioEstado {
    estado: EstadoIdea,
}

/// Guarda el cambio que hace `cambiar` sobre la idea (si lo hace) y vuelve a indexarla.
/// `cambiar` recibe el encabezado y el texto con que está guardada la idea ahora.
/// Devuelve `false` si el proyecto o la idea no existen.
fn modificar_idea(
    estado: &Estado,
    slug: &str,
    id: &str,
    cambiar: impl FnOnce(&mut Idea, &str) -> Result<bool>,
) -> Result<bool> {
    let Some((_, mut idea, cuerpo)) = buscar_idea(estado, slug, id)? else {
        return Ok(false);
    };
    if cambiar(&mut idea, &cuerpo)? {
        estado.biblioteca.guardar_idea(&idea, &cuerpo, AUTOR_WEB)?;
    }
    // El índice se deriva de la biblioteca. Se actualiza siempre, aunque nada haya cambiado,
    // para que repetir la petición arregle un fallo anterior al indexar.
    estado.indice.indexar(&doc_de_idea(&idea, &cuerpo))?;
    Ok(true)
}

/// `POST /p/{slug}/idea/{id}/estado`: cambia el estado de la idea.
pub(super) async fn cambiar_estado(
    State(estado): State<Arc<Estado>>,
    Path((slug, id)): Path<(String, String)>,
    encabezados: HeaderMap,
    formulario: Result<Form<FormularioEstado>, FormRejection>,
) -> Response {
    if !origen_local(&encabezados) {
        return pagina_error(StatusCode::FORBIDDEN, "La petición no viene de una página de esta biblioteca.");
    }
    if !segmento_valido(&slug) || !segmento_valido(&id) {
        return no_encontrado().await;
    }
    let Ok(Form(formulario)) = formulario else {
        return pagina_error(StatusCode::BAD_REQUEST, "El estado indicado no es válido.");
    };
    let destino = format!("/p/{slug}/idea/{id}");
    let datos = en_bloqueante(move || {
        // Cambiar el estado es una decisión explícita de la persona: no depende de lo que mostró
        // la página, así que aquí no se compara ninguna huella.
        modificar_idea(&estado, &slug, &id, |idea, _| {
            if idea.estado == formulario.estado {
                return Ok(false);
            }
            idea.estado = formulario.estado;
            idea.actualizada = Utc::now();
            Ok(true)
        })
    })
    .await;
    resultado_de_idea(datos, &destino, "cambiar el estado de una idea").await
}

/// `POST /p/{slug}/idea/{id}/revisada`: marca la idea como revisada, pero solo si sigue siendo la
/// que mostró la página (la huella que manda el formulario). Si la reconstrucción la reescribió
/// mientras la página estaba abierta, no se escribe nada y se vuelve a la idea, que se muestra con
/// el texto nuevo todavía sin revisar.
pub(super) async fn marcar_revisada(
    State(estado): State<Arc<Estado>>,
    Path((slug, id)): Path<(String, String)>,
    encabezados: HeaderMap,
    formulario: Result<Form<FormularioRevision>, FormRejection>,
) -> Response {
    if !origen_local(&encabezados) {
        return pagina_error(StatusCode::FORBIDDEN, "La petición no viene de una página de esta biblioteca.");
    }
    if !segmento_valido(&slug) || !segmento_valido(&id) {
        return no_encontrado().await;
    }
    let destino = format!("/p/{slug}/idea/{id}");
    let huella_mostrada = huella_enviada(formulario);
    let datos = en_bloqueante(move || {
        modificar_idea(&estado, &slug, &id, |idea, cuerpo| {
            // Sin huella, o con la de una versión anterior de la idea, no se da por revisado un
            // texto que la persona no vio.
            if idea.revisada || huella_de_idea(idea, cuerpo)? != huella_mostrada {
                return Ok(false);
            }
            idea.revisada = true;
            Ok(true)
        })
    })
    .await;
    resultado_de_idea(datos, &destino, "marcar una idea como revisada").await
}

async fn resultado_de_idea(datos: Result<bool>, destino: &str, contexto: &str) -> Response {
    match datos {
        Ok(true) => volver_a(destino),
        Ok(false) => no_encontrado().await,
        Err(error) => error_interno(contexto, error),
    }
}

/// `GET /p/{slug}/decisiones`: «Vigentes» y «Descartadas».
pub(super) async fn decisiones(State(estado): State<Arc<Estado>>, Path(slug): Path<String>) -> Response {
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
    let datos = en_bloqueante(move || {
        let Some(proyecto) = proyecto_registrado(&estado, &slug)? else {
            return Ok(None);
        };
        let mut decisiones = estado.biblioteca.listar_decisiones(&proyecto.slug)?;
        decisiones.sort_by(|a, b| b.0.actualizada.cmp(&a.0.actualizada).then_with(|| a.0.id.cmp(&b.0.id)));
        Ok(Some((proyecto.nombre, proyecto.slug, decisiones)))
    })
    .await;
    let (nombre, slug, decisiones) = match datos {
        Ok(Some(datos)) => datos,
        Ok(None) => return no_encontrado().await,
        Err(error) => return error_interno("decisiones", error),
    };
    let grupos = [
        (EstadoDecision::Vigente, "vigentes", "Vigentes"),
        (EstadoDecision::Descartada, "descartadas", "Descartadas"),
    ]
    .into_iter()
    .map(|(estado, clave, etiqueta)| GrupoDecisiones {
        clave,
        etiqueta,
        decisiones: decisiones
            .iter()
            .filter(|(decision, _)| decision.estado == estado)
            .map(|(decision, cuerpo)| vista_de_decision(decision, cuerpo))
            .collect(),
    })
    .collect();
    renderizar(DecisionesTemplate {
        titulo: format!("Decisiones de {nombre}"),
        slug,
        nombre,
        grupos,
    })
}

fn vista_de_decision(decision: &Decision, cuerpo: &str) -> DecisionVista {
    DecisionVista {
        id: decision.id.clone(),
        titulo: decision.titulo.clone(),
        revision: texto_revision(decision.revisada),
        origen: origen_texto(&decision.origen),
        componentes: componentes_en_texto(&decision.componentes),
        actualizada: fecha_corta(decision.actualizada),
        cuerpo: cuerpo.to_owned(),
        fuentes: decision.fuentes.iter().map(|fuente| fuente_vista(fuente)).collect(),
    }
}
