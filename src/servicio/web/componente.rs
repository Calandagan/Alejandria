use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;

use crate::servicio::herramientas::{Estado, origen_texto};

use super::comun::{
    en_bloqueante, error_interno, no_encontrado, proyecto_registrado, renderizar, segmento_valido,
};
use super::entrada::{FuenteVista, fuente_vista};

#[derive(Template)]
#[template(path = "componente.html")]
struct ComponenteTemplate {
    titulo: String,
    slug: String,
    componente: String,
    actualizada: String,
    origen: &'static str,
    cuerpo: String,
    fuentes: Vec<FuenteVista>,
}

/// `GET /p/{slug}/componente/{c}`: la página del componente, con sus fuentes.
pub(super) async fn componente(
    State(estado): State<Arc<Estado>>,
    Path((slug, componente)): Path<(String, String)>,
) -> Response {
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
    let slug_buscado = slug.clone();
    let datos = en_bloqueante(move || {
        let Some(proyecto) = proyecto_registrado(&estado, &slug_buscado)? else {
            return Ok(None);
        };
        // El nombre solo se compara con el de las páginas que existen, nunca arma una ruta: puede
        // llevar espacios o acentos, y uno que no existe es "no encontrada", no un error.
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
        titulo: format!("Componente {} de {nombre}", pagina.componente),
        slug,
        actualizada: pagina.actualizada.format("%Y-%m-%d").to_string(),
        origen: origen_texto(&pagina.origen),
        cuerpo,
        fuentes: pagina.fuentes.iter().map(|fuente| fuente_vista(fuente)).collect(),
        componente: pagina.componente,
    })
}
