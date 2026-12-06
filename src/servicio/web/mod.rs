mod buscar;
mod comun;
mod conversacion;
mod entrada;
mod estanteria;
mod proyecto;

use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;

use super::herramientas::Estado;

const ESTILO: &str = include_str!("../../../estatico/estilo.css");

/// Crea las rutas web de la biblioteca local.
pub fn ruta_web(estado: Arc<Estado>) -> Router {
    Router::new()
        .route("/", get(estanteria::estanteria))
        .route("/p/{slug}", get(proyecto::proyecto))
        .route("/p/{slug}/ficha", get(proyecto::ficha_completa))
        .route("/e/{slug}/{id}", get(entrada::entrada))
        .route("/c/{herramienta}/{sesion}", get(conversacion::conversacion))
        .route("/buscar", get(buscar::buscar))
        .route("/estilo.css", get(estilo))
        .fallback(comun::no_encontrado)
        .with_state(estado)
}

async fn estilo() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/css; charset=utf-8"))],
        ESTILO,
    )
}
