use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;

use crate::config::Idioma;

use super::comun::{
    en_bloqueante, error_interno, no_encontrado, origen_en, proyecto_registrado, renderizar,
    segmento_valido,
};
use super::entrada::{FuenteVista, fuente_vista_en};
use super::{EstadoWeb, idioma_peticion};

#[derive(Template)]
#[template(path = "componente.html")]
struct ComponenteTemplate {
    titulo: String,
    en: bool,
    slug: String,
    componente: String,
    actualizada: String,
    origen: &'static str,
    cuerpo: String,
    fuentes: Vec<FuenteVista>,
}

/// `GET /p/{slug}/componente/{c}`: la página del componente, con sus fuentes.
pub(super) async fn componente(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    Path((slug, componente)): Path<(String, String)>,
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
        let pagina = estado
            .biblioteca
            .listar_componentes(&proyecto.slug)?
            .into_iter()
            .find(|(pagina, _)| pagina.componente == componente);
        Ok(pagina.map(|pagina| (proyecto.nombre, pagina)))
    })
    .await;
    let (nombre, (pagina, cuerpo)) = match datos {
        Ok(Some(datos)) => datos,
        Ok(None) => return no_encontrado().await,
        Err(error) => return error_interno("página de componente", error),
    };
    renderizar(ComponenteTemplate {
        titulo: if en {
            format!("Component {} · {nombre}", pagina.componente)
        } else {
            format!("Componente {} de {nombre}", pagina.componente)
        },
        en,
        slug,
        actualizada: pagina.actualizada.format("%Y-%m-%d").to_string(),
        origen: origen_en(&pagina.origen, en),
        cuerpo,
        fuentes: pagina
            .fuentes
            .iter()
            .map(|fuente| fuente_vista_en(fuente, en))
            .collect(),
        componente: pagina.componente,
    })
}
