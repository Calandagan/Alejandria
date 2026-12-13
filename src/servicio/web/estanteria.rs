use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;

use crate::config::Idioma;
use crate::servicio::herramientas::{self, Estado, ProyectoConFicha};

use super::comun::{en_bloqueante, error_interno, renderizar, sin_marca_de_titulo};
use super::{EstadoWeb, idioma_peticion};

#[derive(Template)]
#[template(path = "estanteria.html")]
struct EstanteriaTemplate {
    titulo: &'static str,
    en: bool,
    proyectos: Vec<ProyectoConFicha>,
    sin_proyectos: bool,
}

pub(super) async fn estanteria(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
) -> Response {
    let en = idioma_peticion(&encabezados, web.idioma_defecto) == Idioma::En;
    let estado: Arc<Estado> = Arc::clone(&web.estado);
    let mut proyectos = match en_bloqueante(move || herramientas::proyectos_con_ficha(&estado)).await {
        Ok(proyectos) => proyectos,
        Err(error) => return error_interno("estantería", error),
    };
    for proyecto in &mut proyectos {
        proyecto.primera_linea = sin_marca_de_titulo(&proyecto.primera_linea).to_owned();
    }
    let sin_proyectos = proyectos.is_empty();
    renderizar(EstanteriaTemplate {
        titulo: if en { "Shelf" } else { "Estantería" },
        en,
        proyectos,
        sin_proyectos,
    })
}
