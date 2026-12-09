mod buscar;
mod componente;
mod comun;
mod conversacion;
mod entrada;
mod estanteria;
mod ideas;
mod proyecto;

use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};

use super::herramientas::Estado;

const ESTILO: &str = include_str!("../../../estatico/estilo.css");

/// Crea las rutas web de la biblioteca local.
pub fn ruta_web(estado: Arc<Estado>) -> Router {
    Router::new()
        .route("/", get(estanteria::estanteria))
        .route("/p/{slug}", get(proyecto::proyecto))
        .route("/p/{slug}/ficha", get(proyecto::ficha_completa))
        .route("/p/{slug}/componente/{c}", get(componente::componente))
        .route("/p/{slug}/ideas", get(ideas::tablero))
        .route("/p/{slug}/idea/{id}", get(ideas::detalle))
        .route("/p/{slug}/decisiones", get(ideas::decisiones))
        // Las únicas escrituras de la web: cada una exige que la petición venga de esta misma página.
        .route("/p/{slug}/idea/{id}/estado", post(ideas::cambiar_estado))
        .route("/p/{slug}/idea/{id}/revisada", post(ideas::marcar_revisada))
        .route("/p/{slug}/revision/ficha", post(proyecto::marcar_ficha_revisada))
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
