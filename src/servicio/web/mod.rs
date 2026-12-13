mod buscar;
mod componente;
mod comun;
mod conversacion;
mod entrada;
mod escriba;
mod estanteria;
mod ideas;
mod proyecto;

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::rejection::FormRejection;
use axum::extract::{Form, FromRef, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde::Deserialize;

use crate::escriba::selector::SelectorProveedor;
use super::herramientas::Estado;

const ESTILO: &str = include_str!("../../../estatico/estilo.css");
const POLITICA_CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'self'";
const COOKIE_TEMA: &str = "alejandria_tema";
const LIMITE_HTML_TEMA: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TemaWeb {
    Auto,
    Claro,
    Oscuro,
}

#[derive(Deserialize, Default)]
struct FormularioTema {
    #[serde(default)]
    tema: String,
    #[serde(default)]
    volver: String,
}

#[derive(Clone)]
pub(super) struct EstadoWeb {
    pub estado: Arc<Estado>,
    pub selector_escriba: Option<Arc<SelectorProveedor>>,
}

impl FromRef<EstadoWeb> for Arc<Estado> {
    fn from_ref(web: &EstadoWeb) -> Self {
        Arc::clone(&web.estado)
    }
}

/// Crea las rutas web de la biblioteca local.
pub fn ruta_web(estado: Arc<Estado>) -> Router {
    ruta_web_con_selector(estado, None)
}

/// Igual que `ruta_web`, habilitando además la vista y cambio en caliente del modelo del escriba.
pub fn ruta_web_con_selector(
    estado: Arc<Estado>,
    selector_escriba: Option<Arc<SelectorProveedor>>,
) -> Router {
    let estado_web = EstadoWeb {
        estado,
        selector_escriba,
    };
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
        .route("/escriba", get(escriba::escriba))
        .route("/escriba/perfil", post(escriba::cambiar_perfil))
        .route("/tema", post(cambiar_tema))
        .route("/e/{slug}/{id}", get(entrada::entrada))
        .route("/c/{herramienta}/{sesion}", get(conversacion::conversacion))
        .route("/buscar", get(buscar::buscar))
        .route("/estilo.css", get(estilo))
        .fallback(comun::no_encontrado)
        .layer(middleware::from_fn(cabeceras_seguridad))
        .with_state(estado_web)
}

async fn cambiar_tema(
    encabezados: HeaderMap,
    formulario: std::result::Result<Form<FormularioTema>, FormRejection>,
) -> Response {
    if !comun::origen_local(&encabezados) {
        return comun::pagina_error(
            StatusCode::FORBIDDEN,
            "La petición no viene de una página de esta biblioteca.",
        );
    }
    let Form(datos) = match formulario {
        Ok(datos) => datos,
        Err(_) => {
            return comun::pagina_error(
                StatusCode::BAD_REQUEST,
                "No se pudo cambiar el tema de color.",
            );
        }
    };
    let cookie = match datos.tema.trim() {
        "claro" => format!("{COOKIE_TEMA}=claro; Path=/; SameSite=Lax; HttpOnly; Max-Age=31536000"),
        "oscuro" => {
            format!("{COOKIE_TEMA}=oscuro; Path=/; SameSite=Lax; HttpOnly; Max-Age=31536000")
        }
        "auto" | "" => format!("{COOKIE_TEMA}=; Path=/; SameSite=Lax; HttpOnly; Max-Age=0"),
        _ => {
            return comun::pagina_error(
                StatusCode::BAD_REQUEST,
                "El tema solicitado no es válido.",
            );
        }
    };
    let destino = ruta_retorno_segura(&datos.volver);
    let mut respuesta = Redirect::to(destino).into_response();
    if let Ok(valor) = HeaderValue::from_str(&cookie) {
        respuesta.headers_mut().append(header::SET_COOKIE, valor);
    }
    respuesta
}

fn extraer_tema(encabezados: &HeaderMap) -> TemaWeb {
    for valor in encabezados.get_all(header::COOKIE) {
        let Ok(texto) = valor.to_str() else {
            continue;
        };
        for par in texto.split(';') {
            let Some((nombre, contenido)) = par.split_once('=') else {
                continue;
            };
            if nombre.trim() == COOKIE_TEMA {
                return match contenido.trim() {
                    "claro" => TemaWeb::Claro,
                    "oscuro" => TemaWeb::Oscuro,
                    _ => TemaWeb::Auto,
                };
            }
        }
    }
    TemaWeb::Auto
}

fn ruta_retorno_segura(ruta: &str) -> &str {
    let limpia = ruta.trim();
    if limpia.starts_with('/')
        && !limpia.starts_with("//")
        && !limpia.starts_with("/tema")
        && !limpia.contains('\\')
        && !limpia.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        limpia
    } else {
        "/"
    }
}

fn escapar_atributo(texto: &str) -> String {
    texto
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn inyectar_tema_en_html(mut html: String, tema: TemaWeb, ruta_actual: &str) -> String {
    let destino = ruta_retorno_segura(ruta_actual);
    if destino != "/" {
        let buscado = "<input type=\"hidden\" name=\"volver\" value=\"/\">";
        let reemplazo = format!(
            "<input type=\"hidden\" name=\"volver\" value=\"{}\">",
            escapar_atributo(destino)
        );
        html = html.replacen(buscado, &reemplazo, 1);
    }
    match tema {
        TemaWeb::Auto => html,
        TemaWeb::Claro => html
            .replacen("<html lang=\"es\">", "<html lang=\"es\" data-tema=\"claro\">", 1)
            .replacen(
                "value=\"claro\" class=\"tema-opcion tema-claro\" aria-pressed=\"false\"",
                "value=\"claro\" class=\"tema-opcion tema-claro\" aria-pressed=\"true\"",
                1,
            )
            .replacen(
                "value=\"auto\" class=\"tema-opcion tema-auto\" aria-pressed=\"true\"",
                "value=\"auto\" class=\"tema-opcion tema-auto\" aria-pressed=\"false\"",
                1,
            ),
        TemaWeb::Oscuro => html
            .replacen("<html lang=\"es\">", "<html lang=\"es\" data-tema=\"oscuro\">", 1)
            .replacen(
                "value=\"oscuro\" class=\"tema-opcion tema-oscuro\" aria-pressed=\"false\"",
                "value=\"oscuro\" class=\"tema-opcion tema-oscuro\" aria-pressed=\"true\"",
                1,
            )
            .replacen(
                "value=\"auto\" class=\"tema-opcion tema-auto\" aria-pressed=\"true\"",
                "value=\"auto\" class=\"tema-opcion tema-auto\" aria-pressed=\"false\"",
                1,
            ),
    }
}

async fn cabeceras_seguridad(solicitud: Request, siguiente: Next) -> Response {
    let tema = extraer_tema(solicitud.headers());
    let ruta_actual = solicitud
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| "/".to_owned());

    let mut respuesta = siguiente.run(solicitud).await;
    let es_html = respuesta
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|valor| valor.to_str().ok())
        .is_some_and(|tipo| tipo.starts_with("text/html"));

    if es_html && (tema != TemaWeb::Auto || ruta_actual != "/") {
        let (mut partes, cuerpo) = respuesta.into_parts();
        if let Ok(bytes) = to_bytes(cuerpo, LIMITE_HTML_TEMA).await {
            if let Ok(html) = String::from_utf8(bytes.to_vec()) {
                let actualizado = inyectar_tema_en_html(html, tema, &ruta_actual);
                partes.headers.remove(header::CONTENT_LENGTH);
                respuesta = Response::from_parts(partes, Body::from(actualizado));
            } else {
                respuesta = Response::from_parts(partes, Body::from(bytes));
            }
        } else {
            respuesta = Response::from_parts(partes, Body::empty());
        }
    }

    let cabeceras = respuesta.headers_mut();
    cabeceras.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    cabeceras.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLITICA_CSP));
    cabeceras.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    cabeceras.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    if es_html {
        cabeceras.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    respuesta
}

async fn estilo() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/css; charset=utf-8"))],
        ESTILO,
    )
}
