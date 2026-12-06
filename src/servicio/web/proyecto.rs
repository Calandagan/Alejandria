use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use chrono::NaiveDate;
use serde::Deserialize;

use crate::servicio::herramientas::{
    EntradaProyecto, Estado, ResumenProyecto, SenalProyecto, donde_quedamos_estructurado,
};

use super::comun::{
    en_bloqueante, error_interno, no_encontrado, pagina_error, renderizar, segmento_valido,
    proyecto_registrado, sin_marca_de_titulo,
};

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
}

struct RecienteVista<'a> {
    entrada: &'a EntradaProyecto,
    campos: Vec<(&'static str, String)>,
}

#[derive(Template)]
#[template(path = "proyecto.html")]
struct ProyectoTemplate<'a> {
    titulo: &'a str,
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
}

#[derive(Template)]
#[template(
    source = r##"<!doctype html><html lang="es"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Ficha completa · Alejandría</title><link rel="stylesheet" href="/estilo.css"></head><body><a href="#contenido">Saltar al contenido</a><nav aria-label="Navegación principal"><a href="/">Estantería</a></nav><main id="contenido"><p><a href="/p/{{ slug }}">Volver al proyecto</a></p><h1>{{ titulo }}</h1><section aria-labelledby="ficha-titulo"><h2 id="ficha-titulo">Ficha completa</h2>{% if ficha.is_empty() %}<p>Sin ficha todavía.</p>{% else %}<pre class="texto">{{ ficha }}</pre>{% endif %}</section></main><footer><p>Biblioteca local de proyectos</p></footer></body></html>"##,
    ext = "html"
)]
struct FichaCompletaTemplate {
    titulo: String,
    slug: String,
    ficha: String,
}

pub(super) async fn proyecto(
    State(estado): State<Arc<Estado>>,
    Path(slug): Path<String>,
    query: std::result::Result<Query<FiltrosQuery>, QueryRejection>,
) -> Response {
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
    let datos = en_bloqueante(move || donde_quedamos_estructurado(&estado, &slug_buscado)).await;
    let resumen = match datos {
        Ok(Some(resumen)) => resumen,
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
                && filtro_contiene(&filtros.verificacion, &entrada.verificacion)
                && desde.is_none_or(|fecha| entrada.fecha.date_naive() >= fecha)
                && hasta.is_none_or(|fecha| entrada.fecha.date_naive() <= fecha)
        })
        .map(|entrada| EntradaVista {
            entrada,
            fecha: entrada.fecha.format("%Y-%m-%d %H:%M UTC").to_string(),
            componentes: if entrada.componentes.is_empty() {
                "Sin componentes declarados".into()
            } else {
                entrada.componentes.join(", ")
            },
            que_hice: entrada.que_hice.clone(),
            por_que: entrada.por_que.clone(),
            ubicacion: entrada.ubicacion.clone(),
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
    renderizar_proyecto(ProyectoTemplate {
        titulo: &resumen.nombre,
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
    }, &slug)
}

pub(super) async fn ficha_completa(
    State(estado): State<Arc<Estado>>,
    Path(slug): Path<String>,
) -> Response {
    if !segmento_valido(&slug) {
        return no_encontrado().await;
    }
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
        Ok(Some((titulo, slug, ficha))) => renderizar(FichaCompletaTemplate { titulo, slug, ficha }),
        Ok(None) => no_encontrado().await,
        Err(error) => error_interno("ficha completa", error),
    }
}

fn renderizar_proyecto(plantilla: ProyectoTemplate<'_>, slug: &str) -> Response {
    match plantilla.render() {
        Ok(mut html) => {
            for vista in &plantilla.entradas {
                let identificador = format!(
                    "<p>Identificador: {}</p>",
                    escapar_html(&vista.entrada.id)
                );
                let mut detalle = format!(
                    "{identificador}\n              <p>Ubicación: <span class=\"texto\">{}</span></p>",
                    escapar_html(&vista.ubicacion),
                );
                if !vista.entrada.pendiente_de_procesar
                    && (!vista.que_hice.is_empty() || !vista.por_que.is_empty())
                {
                    detalle.push_str(&format!(
                        "\n              <p>Qué hizo: <span class=\"texto\">{}</span></p>\n              <p>Por qué: <span class=\"texto\">{}</span></p>",
                        escapar_html(&vista.que_hice),
                        escapar_html(&vista.por_que),
                    ));
                }
                html = html.replacen(&identificador, &detalle, 1);
            }
            let enlace = format!(
                "<h3>Ficha</h3>\n    <p><a href=\"/p/{slug}/ficha\">Ver ficha completa</a></p>"
            );
            Html(html.replacen("<h3>Ficha</h3>", &enlace, 1)).into_response()
        }
        Err(error) => error_interno("plantilla HTML", error),
    }
}

fn escapar_html(texto: &str) -> String {
    texto
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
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
