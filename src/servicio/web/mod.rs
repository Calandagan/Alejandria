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
use axum::extract::{Form, FromRef, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde::Deserialize;

use crate::config::Idioma;
use crate::escriba::selector::SelectorProveedor;
use super::herramientas::Estado;

const ESTILO: &str = include_str!("../../../estatico/estilo.css");
const POLITICA_CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'self'";
const COOKIE_TEMA: &str = "alejandria_tema";
const COOKIE_IDIOMA: &str = "alejandria_idioma";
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

#[derive(Deserialize, Default)]
struct FormularioIdioma {
    #[serde(default)]
    idioma: String,
    #[serde(default)]
    volver: String,
}

#[derive(Clone)]
pub(super) struct EstadoWeb {
    pub estado: Arc<Estado>,
    pub selector_escriba: Option<Arc<SelectorProveedor>>,
    pub idioma_defecto: Idioma,
}

impl FromRef<EstadoWeb> for Arc<Estado> {
    fn from_ref(web: &EstadoWeb) -> Self {
        Arc::clone(&web.estado)
    }
}

/// Crea las rutas web de la biblioteca local.
pub fn ruta_web(estado: Arc<Estado>) -> Router {
    ruta_web_con_opciones(estado, None, Idioma::Es)
}

/// Igual que `ruta_web`, habilitando además la vista y cambio en caliente del modelo del escriba.
pub fn ruta_web_con_selector(
    estado: Arc<Estado>,
    selector_escriba: Option<Arc<SelectorProveedor>>,
) -> Router {
    ruta_web_con_opciones(estado, selector_escriba, Idioma::Es)
}

/// Igual que `ruta_web`, permitiendo configurar el selector del escriba y el idioma por defecto.
pub fn ruta_web_con_opciones(
    estado: Arc<Estado>,
    selector_escriba: Option<Arc<SelectorProveedor>>,
    idioma_defecto: Idioma,
) -> Router {
    let estado_web = EstadoWeb {
        estado,
        selector_escriba,
        idioma_defecto,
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
        .route("/escriba/idioma", post(escriba::cambiar_idioma_escriba))
        .route("/escriba/probar", post(escriba::probar_perfil))
        .route("/escriba/reintentar", post(escriba::reintentar_trabajos))
        .route("/tema", post(cambiar_tema))
        .route("/idioma", post(cambiar_idioma))
        .route("/e/{slug}/{id}", get(entrada::entrada))
        .route("/c/{herramienta}/{sesion}", get(conversacion::conversacion))
        .route("/buscar", get(buscar::buscar))
        .route("/estilo.css", get(estilo))
        .fallback(comun::no_encontrado)
        .layer(middleware::from_fn_with_state(estado_web.clone(), cabeceras_seguridad))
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

async fn cambiar_idioma(
    encabezados: HeaderMap,
    formulario: std::result::Result<Form<FormularioIdioma>, FormRejection>,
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
                "No se pudo cambiar el idioma.",
            );
        }
    };
    let Some(idioma) = Idioma::desde_codigo(&datos.idioma) else {
        return comun::pagina_error(
            StatusCode::BAD_REQUEST,
            "El idioma solicitado no es válido.",
        );
    };
    let cookie = format!(
        "{COOKIE_IDIOMA}={}; Path=/; SameSite=Lax; HttpOnly; Max-Age=31536000",
        idioma.codigo()
    );
    let destino = ruta_retorno_segura(&datos.volver);
    let mut respuesta = Redirect::to(destino).into_response();
    if let Ok(valor) = HeaderValue::from_str(&cookie) {
        respuesta.headers_mut().append(header::SET_COOKIE, valor);
    }
    respuesta
}

pub(super) fn idioma_peticion(encabezados: &HeaderMap, defecto: Idioma) -> Idioma {
    for valor in encabezados.get_all(header::COOKIE) {
        let Ok(texto) = valor.to_str() else {
            continue;
        };
        for par in texto.split(';') {
            let Some((nombre, contenido)) = par.split_once('=') else {
                continue;
            };
            if nombre.trim() == COOKIE_IDIOMA
                && let Some(idioma) = Idioma::desde_codigo(contenido)
            {
                return idioma;
            }
        }
    }
    defecto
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
        && !limpia.starts_with("/idioma")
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

fn inyectar_preferencias_en_html(
    mut html: String,
    tema: TemaWeb,
    idioma: Idioma,
    ruta_actual: &str,
) -> String {
    let destino = ruta_retorno_segura(ruta_actual);
    if destino != "/" {
        let buscado = "<input type=\"hidden\" name=\"volver\" value=\"/\">";
        let reemplazo = format!(
            "<input type=\"hidden\" name=\"volver\" value=\"{}\">",
            escapar_atributo(destino)
        );
        html = html.replace(buscado, &reemplazo);
    }
    html = match tema {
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
    };
    if idioma == Idioma::En {
        html = html
            .replacen("<html lang=\"es\"", "<html lang=\"en\"", 1)
            .replacen("href=\"#contenido\">Saltar al contenido<", "href=\"#contenido\">Skip to content<", 1)
            .replacen("aria-label=\"Navegación principal\"", "aria-label=\"Main navigation\"", 1)
            .replacen("<a href=\"/\">Estantería</a>", "<a href=\"/\">Shelf</a>", 1)
            .replacen("<a href=\"/buscar\">Buscar</a>", "<a href=\"/buscar\">Search</a>", 1)
            .replacen("<a href=\"/escriba\">Escriba</a>", "<a href=\"/escriba\">Scribe</a>", 1)
            .replacen("aria-label=\"Tema de color\"", "aria-label=\"Color theme\"", 1)
            .replacen(">Claro</button>", ">Light</button>", 1)
            .replacen(">Oscuro</button>", ">Dark</button>", 1)
            .replacen("aria-label=\"Idioma\"", "aria-label=\"Language\"", 1)
            .replacen(
                "value=\"en\" class=\"tema-opcion idioma-en\" aria-pressed=\"false\"",
                "value=\"en\" class=\"tema-opcion idioma-en\" aria-pressed=\"true\"",
                1,
            )
            .replacen(
                "value=\"es\" class=\"tema-opcion idioma-es\" aria-pressed=\"true\"",
                "value=\"es\" class=\"tema-opcion idioma-es\" aria-pressed=\"false\"",
                1,
            )
            .replacen(
                "<footer><p>Biblioteca local de proyectos</p></footer>",
                "<footer><p>Local project library</p></footer>",
                1,
            )
            .replacen(">Volver a la estantería</a>", ">Back to shelf</a>", 1)
            .replacen("<h1>No se encontró</h1>", "<h1>Not found</h1>", 1)
            .replacen("<title>No se encontró ·", "<title>Not found ·", 1)
            .replacen(
                "<p>No se encontró la página solicitada.</p>",
                "<p>The requested page was not found.</p>",
                1,
            )
            .replacen(
                "<h1>No se pudo completar la solicitud</h1>",
                "<h1>Request could not be completed</h1>",
                1,
            );
    }
    html
}

async fn cabeceras_seguridad(
    State(web): State<EstadoWeb>,
    solicitud: Request,
    siguiente: Next,
) -> Response {
    let tema = extraer_tema(solicitud.headers());
    let idioma = idioma_peticion(solicitud.headers(), web.idioma_defecto);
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

    if es_html && (tema != TemaWeb::Auto || idioma != Idioma::Es || ruta_actual != "/") {
        let (mut partes, cuerpo) = respuesta.into_parts();
        if let Ok(bytes) = to_bytes(cuerpo, LIMITE_HTML_TEMA).await {
            if let Ok(html) = String::from_utf8(bytes.to_vec()) {
                let actualizado = inyectar_preferencias_en_html(html, tema, idioma, &ruta_actual);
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
