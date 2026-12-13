use std::sync::Arc;

use anyhow::Result;
use askama::Template;
use axum::extract::{
    Form, Path, Query, State,
    rejection::{FormRejection, QueryRejection},
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::NaiveDate;
use serde::Deserialize;

use crate::config::Idioma;
use crate::documento::huella;
use crate::reconstruccion;
use crate::servicio::herramientas::{
    EntradaProyecto, Estado, ResumenProyecto, SenalProyecto, donde_quedamos_estructurado,
};

use super::escriba::{ReconstruccionVista, reconstruccion_vista};

use super::comun::{
    AUTOR_WEB, FormularioRevision, en_bloqueante, error_interno, huella_enviada, no_encontrado,
    origen_local, pagina_error, proyecto_registrado, renderizar, segmento_url, segmento_valido,
    sin_marca_de_titulo, volver_a,
};
use super::{EstadoWeb, idioma_peticion};

#[derive(Deserialize, Default)]
pub(super) struct FiltrosQuery {
    agente: Option<String>,
    componente: Option<String>,
    origen: Option<String>,
    verificacion: Option<String>,
    desde: Option<String>,
    hasta: Option<String>,
}

struct FiltrosVista {
    agente: String,
    componente: String,
    origen: String,
    verificacion: String,
    desde: String,
    hasta: String,
}

struct EntradaVista<'a> {
    entrada: &'a EntradaProyecto,
    fecha: String,
    componentes: String,
    que_hice: String,
    por_que: String,
    ubicacion: String,
    verificacion: String,
}

struct RecienteVista<'a> {
    entrada: &'a EntradaProyecto,
    campos: Vec<(&'static str, String)>,
}

#[derive(Template)]
#[template(path = "proyecto.html")]
struct ProyectoTemplate<'a> {
    titulo: &'a str,
    en: bool,
    slug: &'a str,
    ficha: Vec<&'a str>,
    resumen: &'a ResumenProyecto,
    recientes: Vec<RecienteVista<'a>>,
    pendientes: Vec<String>,
    ideas: Vec<String>,
    avisos: Vec<String>,
    entradas: Vec<EntradaVista<'a>>,
    filtros: FiltrosVista,
    sin_entradas: bool,
    /// Los componentes que tienen página, con su nombre ya codificado para la ruta.
    componentes: Vec<(String, String)>,
    /// «Revisada», «Sin revisar» o vacío cuando el proyecto no tiene ficha.
    revision_ficha: &'static str,
    ficha_revisada: bool,
    /// Huella del texto de `FICHA.md` que se leyó para esta página; el botón de revisar la devuelve.
    huella_ficha: String,
    /// Estado de la reconstrucción aprobada del proyecto (0 o 1 elementos).
    reconstruccion: Vec<ReconstruccionVista>,
}

/// Si una persona ya revisó la ficha tal como está ahora.
enum RevisionFicha {
    SinFicha,
    Revisada,
    SinRevisar,
}

impl RevisionFicha {
    fn texto(&self, en: bool) -> &'static str {
        match (self, en) {
            (Self::SinFicha, _) => "",
            (Self::Revisada, true) => "Reviewed",
            (Self::Revisada, false) => "Revisada",
            (Self::SinRevisar, true) => "Unreviewed",
            (Self::SinRevisar, false) => "Sin revisar",
        }
    }
}

/// La ficha como está en `FICHA.md`, o `None` si no hay o está vacía.
fn ficha_guardada(estado: &Estado, slug: &str) -> Result<Option<String>> {
    Ok(estado.biblioteca.leer_ficha(slug)?.filter(|ficha| !ficha.is_empty()))
}

/// Se compara la huella de la ficha de ahora con la que quedó en `revision.toml`. Devuelve
/// también esa huella (vacía si no hay ficha): el botón de revisar la manda de vuelta para que
/// solo se marque como revisado el texto que la persona tenía delante.
fn revision_de_la_ficha(estado: &Estado, slug: &str) -> Result<(RevisionFicha, String)> {
    let Some(ficha) = ficha_guardada(estado, slug)? else {
        return Ok((RevisionFicha::SinFicha, String::new()));
    };
    let revision = estado.biblioteca.leer_revision(slug)?;
    let huella_ficha = huella(&ficha);
    let revisada = revision.ficha_revisada_hash.as_deref() == Some(huella_ficha.as_str());
    Ok((if revisada { RevisionFicha::Revisada } else { RevisionFicha::SinRevisar }, huella_ficha))
}

#[derive(Template)]
#[template(path = "ficha.html")]
struct FichaCompletaTemplate {
    titulo: String,
    en: bool,
    slug: String,
    ficha: String,
}

pub(super) async fn proyecto(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    Path(slug): Path<String>,
    query: std::result::Result<Query<FiltrosQuery>, QueryRejection>,
) -> Response {
    let en = idioma_peticion(&encabezados, web.idioma_defecto) == Idioma::En;
    let estado = Arc::clone(&web.estado);
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
    let Query(filtros) = match query {
        Ok(query) => query,
        Err(_) => return pagina_error(StatusCode::BAD_REQUEST, "No se pudo aplicar el filtro."),
    };
    let desde = match fecha_filtro(filtros.desde.as_deref()) {
        Ok(fecha) => fecha,
        Err(()) => return pagina_error(StatusCode::BAD_REQUEST, "La fecha inicial no es válida."),
    };
    let hasta = match fecha_filtro(filtros.hasta.as_deref()) {
        Ok(fecha) => fecha,
        Err(()) => return pagina_error(StatusCode::BAD_REQUEST, "La fecha final no es válida."),
    };
    if matches!((desde, hasta), (Some(desde), Some(hasta)) if desde > hasta) {
        return pagina_error(
            StatusCode::BAD_REQUEST,
            "La fecha inicial debe ser anterior o igual a la fecha final.",
        );
    }

    let slug_buscado = slug.clone();
    let datos = en_bloqueante(move || {
        // La huella se lee antes que el resumen: si la ficha cambia entre las dos lecturas, la
        // página muestra el texto más nuevo con una huella vieja y el botón no registra nada.
        let revision = revision_de_la_ficha(&estado, &slug_buscado)?;
        let Some(resumen) = donde_quedamos_estructurado(&estado, &slug_buscado)? else {
            return Ok(None);
        };
        let componentes: Vec<String> = estado
            .biblioteca
            .listar_componentes(&slug_buscado)?
            .into_iter()
            .map(|(pagina, _)| pagina.componente)
            .collect();
        let mut rec_vista = Vec::new();
        if let Some(datos_raiz) = estado.biblioteca.raiz().parent()
            && let Some(rec) =
                reconstruccion::estado_estructurado(&estado.indice, datos_raiz, &slug_buscado)?
        {
            rec_vista.push(reconstruccion_vista(resumen.nombre.clone(), rec));
        }
        Ok(Some((resumen, componentes, revision, rec_vista)))
    })
    .await;
    let (resumen, componentes, (revision, huella_ficha), reconstruccion) = match datos {
        Ok(Some(datos)) => datos,
        Ok(None) => return no_encontrado().await,
        Err(error) => return error_interno("ficha del proyecto", error),
    };

    let entradas: Vec<_> = resumen
        .entradas()
        .iter()
        .filter(|entrada| {
            filtro_contiene(&filtros.agente, &entrada.agente)
                && filtro_contiene(&filtros.componente, &entrada.componentes.join(" "))
                && filtro_contiene(&filtros.origen, &entrada.origen)
                && filtro_contiene(&filtros.verificacion, &entrada.verificacion_para_filtrar())
                && desde.is_none_or(|fecha| entrada.fecha.date_naive() >= fecha)
                && hasta.is_none_or(|fecha| entrada.fecha.date_naive() <= fecha)
        })
        .map(|entrada| EntradaVista {
            entrada,
            fecha: entrada.fecha.format("%Y-%m-%d %H:%M UTC").to_string(),
            componentes: if entrada.componentes.is_empty() {
                if en {
                    "No components declared".into()
                } else {
                    "Sin componentes declarados".into()
                }
            } else {
                entrada.componentes.join(", ")
            },
            que_hice: entrada.que_hice.clone(),
            por_que: entrada.por_que.clone(),
            ubicacion: entrada.ubicacion.clone(),
            verificacion: entrada.verificacion_resumen_visible(),
        })
        .collect();
    let sin_entradas = entradas.is_empty();
    let ficha = ficha_en_lista(&resumen.ficha);
    let recientes = resumen
        .ultimos_cambios()
        .iter()
        .map(|entrada| RecienteVista {
            entrada,
            campos: entrada.detalle_breve(),
        })
        .collect();
    let pendientes = resumen.pendientes.iter().map(SenalProyecto::resumen).collect();
    let ideas = resumen.ideas.iter().map(SenalProyecto::resumen).collect();
    let avisos = resumen.avisos.iter().map(SenalProyecto::resumen).collect();
    renderizar(ProyectoTemplate {
        titulo: &resumen.nombre,
        en,
        slug: &slug,
        ficha,
        resumen: &resumen,
        recientes,
        pendientes,
        ideas,
        avisos,
        entradas,
        filtros: FiltrosVista {
            agente: filtros.agente.unwrap_or_default(),
            componente: filtros.componente.unwrap_or_default(),
            origen: filtros.origen.unwrap_or_default(),
            verificacion: filtros.verificacion.unwrap_or_default(),
            desde: filtros.desde.unwrap_or_default(),
            hasta: filtros.hasta.unwrap_or_default(),
        },
        sin_entradas,
        componentes: componentes
            .into_iter()
            .map(|nombre| {
                let ruta = segmento_url(&nombre);
                (nombre, ruta)
            })
            .collect(),
        revision_ficha: revision.texto(en),
        ficha_revisada: matches!(revision, RevisionFicha::Revisada),
        huella_ficha,
        reconstruccion,
    })
}

/// `POST /p/{slug}/revision/ficha`: guarda la huella de la ficha como la ya revisada, pero solo si
/// la ficha sigue siendo la que mostró la página (la huella que manda el formulario). Si cambió
/// mientras la página estaba abierta, no se escribe nada y se vuelve a la página, que muestra la
/// ficha nueva todavía sin revisar.
pub(super) async fn marcar_ficha_revisada(
    State(estado): State<Arc<Estado>>,
    Path(slug): Path<String>,
    encabezados: HeaderMap,
    formulario: std::result::Result<Form<FormularioRevision>, FormRejection>,
) -> Response {
    if !origen_local(&encabezados) {
        return pagina_error(StatusCode::FORBIDDEN, "La petición no viene de una página de esta biblioteca.");
    }
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
    let destino = format!("/p/{slug}");
    let huella_mostrada = huella_enviada(formulario);
    let datos = en_bloqueante(move || {
        if proyecto_registrado(&estado, &slug)?.is_none() {
            return Ok(None);
        }
        let Some(ficha) = ficha_guardada(&estado, &slug)? else {
            return Ok(Some(false));
        };
        let huella = huella(&ficha);
        if huella != huella_mostrada {
            // La ficha cambió después de mostrarse (o el formulario no trae huella): no se da
            // por revisado un texto que la persona no vio.
            return Ok(Some(true));
        }
        // Se conserva el resto de `revision.toml`, y no se escribe si no hay nada nuevo.
        let mut revision = estado.biblioteca.leer_revision(&slug)?;
        if revision.ficha_revisada_hash.as_deref() != Some(huella.as_str()) {
            revision.ficha_revisada_hash = Some(huella);
            estado.biblioteca.guardar_revision(&slug, &revision, AUTOR_WEB)?;
        }
        Ok(Some(true))
    })
    .await;
    match datos {
        Ok(Some(true)) => volver_a(&destino),
        Ok(Some(false)) => pagina_error(StatusCode::BAD_REQUEST, "El proyecto no tiene ficha que revisar."),
        Ok(None) => no_encontrado().await,
        Err(error) => error_interno("marcar la ficha como revisada", error),
    }
}

pub(super) async fn ficha_completa(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    Path(slug): Path<String>,
) -> Response {
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
    let en = idioma_peticion(&encabezados, web.idioma_defecto) == Idioma::En;
    let estado = Arc::clone(&web.estado);
    let slug_buscado = slug.clone();
    let datos = en_bloqueante(move || {
        let Some(proyecto) = proyecto_registrado(&estado, &slug_buscado)? else {
            return Ok(None);
        };
        let ficha = estado.biblioteca.leer_ficha(&proyecto.slug)?.unwrap_or_default();
        Ok(Some((proyecto.nombre, proyecto.slug, ficha)))
    })
    .await;
    match datos {
        Ok(Some((titulo, slug, ficha))) => {
            renderizar(FichaCompletaTemplate { titulo, en, slug, ficha })
        }
        Ok(None) => no_encontrado().await,
        Err(error) => error_interno("ficha completa", error),
    }
}

fn fecha_filtro(valor: Option<&str>) -> std::result::Result<Option<NaiveDate>, ()> {
    valor
        .filter(|valor| !valor.trim().is_empty())
        .map(|valor| NaiveDate::parse_from_str(valor.trim(), "%Y-%m-%d").map_err(|_| ()))
        .transpose()
}

fn filtro_contiene(filtro: &Option<String>, texto: &str) -> bool {
    filtro
        .as_deref()
        .map(str::trim)
        .filter(|filtro| !filtro.is_empty())
        .is_none_or(|filtro| texto.to_lowercase().contains(&filtro.to_lowercase()))
}

fn ficha_en_lista(ficha: &str) -> Vec<&str> {
    ficha
        .lines()
        .map(sin_marca_de_titulo)
        .map(str::trim_end)
        .map(|linea| {
            linea
                .strip_prefix("- ")
                .or_else(|| linea.strip_prefix("* "))
                .or_else(|| linea.strip_prefix("+ "))
                .unwrap_or(linea)
        })
        .filter(|linea| !linea.is_empty())
        .collect()
}
