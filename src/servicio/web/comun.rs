use std::fmt::Display;

use anyhow::{Context, Result};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

pub(super) use crate::servicio::herramientas::proyecto_registrado;

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorTemplate {
    titulo: &'static str,
    mensaje: &'static str,
}

pub(super) async fn no_encontrado() -> Response {
    pagina_error(StatusCode::NOT_FOUND, "No se encontró la página solicitada.")
}

pub(super) fn pagina_error(estado: StatusCode, mensaje: &'static str) -> Response {
    let titulo = match estado {
        StatusCode::INTERNAL_SERVER_ERROR => "No se pudo cargar",
        StatusCode::NOT_FOUND => "No se encontró",
        _ => "No se pudo completar la solicitud",
    };
    match (ErrorTemplate { titulo, mensaje }).render() {
        Ok(html) => (estado, Html(html)).into_response(),
        Err(error) => {
            registrar_error("plantilla de error", error);
            (estado, mensaje).into_response()
        }
    }
}

pub(super) fn error_interno(contexto: &str, error: impl Display) -> Response {
    registrar_error(contexto, error);
    pagina_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "No pudimos cargar este contenido. Inténtalo de nuevo.",
    )
}

fn registrar_error(contexto: &str, error: impl Display) {
    tracing::warn!(
        operacion = contexto,
        detalle = %format_args!("{error:#}"),
        "No se pudo cargar una página web"
    );
}

pub(super) fn renderizar<T: Template>(plantilla: T) -> Response {
    match plantilla.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => error_interno("plantilla HTML", error),
    }
}

pub(super) async fn en_bloqueante<T, F>(trabajo: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(trabajo)
        .await
        .context("falló la tarea de E/S")?
}

pub(super) fn segmento_valido(valor: &str) -> bool {
    !valor.is_empty()
        && !valor.contains("..")
        && valor
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn sin_marca_de_titulo(linea: &str) -> &str {
    linea.trim_start().trim_start_matches('#').trim_start()
}

#[cfg(test)]
mod pruebas {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use anyhow::anyhow;

    use super::error_interno;

    #[derive(Clone, Default)]
    struct Registro(Arc<Mutex<Vec<u8>>>);

    impl Write for Registro {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn error_interno_registra_toda_la_cadena_de_causas() {
        let registro = Registro::default();
        let destino = registro.clone();
        let suscriptor = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || destino.clone())
            .finish();
        let _guardia = tracing::subscriber::set_default(suscriptor);

        error_interno(
            "prueba",
            anyhow!("causa original").context("contexto externo"),
        );

        let salida = registro.0.lock().unwrap();
        assert!(String::from_utf8_lossy(&salida).contains("contexto externo: causa original"));
    }
}
