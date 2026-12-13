use std::fmt::Display;

use anyhow::{Context, Result};
use askama::Template;
use axum::extract::rejection::FormRejection;
use axum::extract::Form;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::modelo::Origen;
use crate::servicio::herramientas::origen_texto;
pub(super) use crate::servicio::herramientas::proyecto_registrado;

pub(super) fn origen_en(origen: &Origen, en: bool) -> &'static str {
    if !en {
        return origen_texto(origen);
    }
    match origen {
        Origen::Acta => "session record",
        Origen::SinActa => "no session record",
        Origen::Reconstruido => "rebuilt",
    }
}

/// Autor de lo que se escribe desde la página, en el historial de la biblioteca.
pub(super) const AUTOR_WEB: &str = "usuario (web)";

/// Lo que manda un botón de «marcar como revisado»: la huella de lo que la página mostró.
#[derive(Deserialize, Default)]
pub(super) struct FormularioRevision {
    #[serde(default)]
    huella: String,
}

/// La huella que mandó el formulario, o texto vacío si falta o el cuerpo no se pudo leer. Vacío
/// nunca coincide con la huella de un documento, así que la revisión no se registra.
pub(super) fn huella_enviada(formulario: Result<Form<FormularioRevision>, FormRejection>) -> String {
    formulario.map(|Form(formulario)| formulario.huella).unwrap_or_default()
}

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

/// Un POST solo vale si lo envió una página de este mismo servidor: `Origin` igual a
/// `http://<Host de la petición>` o, si no hay `Origin`, un `Referer` dentro de ese host.
/// Un `Origin` que no coincide manda sobre el `Referer`. El host no distingue mayúsculas.
/// La validación global de `app.rs` deja pasar las peticiones sin `Origin`; por eso se repite aquí.
pub(super) fn origen_local(encabezados: &HeaderMap) -> bool {
    let Some(host) = un_solo_valor(encabezados, &header::HOST).flatten().filter(|host| !host.is_empty()) else {
        return false;
    };
    let esperado = format!("http://{host}");
    match un_solo_valor(encabezados, &header::ORIGIN) {
        Some(Some(origen)) => origen.eq_ignore_ascii_case(&esperado),
        // Un `Origin` repetido o ilegible no se puede comparar: se rechaza.
        Some(None) => false,
        None => match un_solo_valor(encabezados, &header::REFERER) {
            Some(Some(referer)) => {
                let prefijo = format!("{esperado}/");
                referer
                    .get(..prefijo.len())
                    .is_some_and(|inicio| inicio.eq_ignore_ascii_case(&prefijo))
            }
            _ => false,
        },
    }
}

/// `None` si falta el encabezado; `Some(None)` si se repite o no es texto.
fn un_solo_valor<'a>(
    encabezados: &'a HeaderMap,
    nombre: &header::HeaderName,
) -> Option<Option<&'a str>> {
    let mut valores = encabezados.get_all(nombre).iter();
    let primero = valores.next()?;
    if valores.next().is_some() {
        return Some(None);
    }
    Some(primero.to_str().ok())
}

/// Responde `303` hacia la página desde la que se envió el formulario.
pub(super) fn volver_a(destino: &str) -> Response {
    Redirect::to(destino).into_response()
}

/// El texto como un segmento de ruta: lo que no es letra ASCII, cifra, `-`, `_`, `.` ni `~`
/// va en porcentaje. Sirve para nombres con espacios o acentos, como el de un componente.
pub(super) fn segmento_url(texto: &str) -> String {
    let mut segmento = String::with_capacity(texto.len());
    for byte in texto.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            segmento.push(char::from(byte));
        } else {
            segmento.push_str(&format!("%{byte:02X}"));
        }
    }
    segmento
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
