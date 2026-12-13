use std::sync::Arc;

use askama::Template;
use axum::extract::{Query, State, rejection::QueryRejection};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;

use crate::config::Idioma;
use crate::indice::{Consulta, Resultado, TipoDoc};
use crate::proyectos::cargar_proyectos;
use crate::servicio::herramientas::Estado;

use super::comun::{
    en_bloqueante, error_interno, no_encontrado, pagina_error, proyecto_registrado, renderizar,
    segmento_url, segmento_valido,
};
use super::entrada::id_documento_para_ruta;
use super::{EstadoWeb, idioma_peticion};

#[derive(Deserialize, Default)]
pub(super) struct BuscarQuery {
    q: Option<String>,
    proyecto: Option<String>,
}

struct ResultadoVista {
    ancla: String,
    href: String,
    id: String,
    proyecto: String,
    tipo: String,
    fecha: String,
    titulo: String,
    fragmento: String,
}

struct ProyectoOpcion {
    slug: String,
    nombre: String,
    seleccionado: bool,
}

#[derive(Template)]
#[template(path = "buscar.html")]
struct BuscarTemplate {
    titulo: &'static str,
    en: bool,
    consulta: String,
    proyectos: Vec<ProyectoOpcion>,
    hay_consulta: bool,
    resultados: Vec<ResultadoVista>,
    sin_resultados: bool,
}

pub(super) async fn buscar(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    query: std::result::Result<Query<BuscarQuery>, QueryRejection>,
) -> Response {
    let en = idioma_peticion(&encabezados, web.idioma_defecto) == Idioma::En;
    let estado: Arc<Estado> = Arc::clone(&web.estado);
    let Query(query) = match query {
        Ok(query) => query,
        Err(_) => return pagina_error(StatusCode::BAD_REQUEST, "No se pudo leer la búsqueda."),
    };
    let proyecto = query.proyecto.unwrap_or_default();
    if !proyecto.is_empty() && !segmento_valido(&proyecto) {
        return no_encontrado().await;
    }
    let consulta = query.q.unwrap_or_default();
    let proyecto_filtro = (!proyecto.is_empty()).then(|| proyecto.clone());
    let hay_consulta = !consulta.trim().is_empty();
    let consulta_busqueda = consulta.clone();
    let datos = en_bloqueante(move || {
        if let Some(slug) = proyecto_filtro.as_deref()
            && proyecto_registrado(&estado, slug)?.is_none()
        {
            return Ok(None);
        }
        let proyectos: Vec<_> = cargar_proyectos(estado.biblioteca.raiz())?
            .into_iter()
            .filter(|proyecto| segmento_valido(&proyecto.slug))
            .collect();
        let resultados = if !hay_consulta {
            Vec::new()
        } else {
            estado.indice.buscar(&Consulta {
                texto: consulta_busqueda,
                proyecto: proyecto_filtro,
                tipo: None,
                agente: None,
                desde: None,
                hasta: None,
                limite: 50,
            })?
        };
        Ok(Some((proyectos, resultados)))
    })
    .await;
    let (proyectos, resultados) = match datos {
        Ok(Some(datos)) => datos,
        Ok(None) => return no_encontrado().await,
        Err(error) => return error_interno("búsqueda", error),
    };
    let proyectos: Vec<ProyectoOpcion> = proyectos
        .into_iter()
        .map(|opcion| ProyectoOpcion {
            seleccionado: opcion.slug == proyecto,
            slug: opcion.slug,
            nombre: opcion.nombre,
        })
        .collect();
    let resultados: Vec<ResultadoVista> = resultados
        .into_iter()
        .enumerate()
        .map(|(numero, resultado)| resultado_vista(resultado, numero, &proyectos))
        .collect();
    let sin_resultados = resultados.is_empty();
    renderizar(BuscarTemplate {
        titulo: if en { "Search" } else { "Buscar" },
        en,
        consulta,
        proyectos,
        hay_consulta,
        resultados,
        sin_resultados,
    })
}

fn resultado_vista(resultado: Resultado, numero: usize, proyectos: &[ProyectoOpcion]) -> ResultadoVista {
    let proyecto_valido = proyectos.iter().any(|proyecto| proyecto.slug == resultado.proyecto);
    let href = if !proyecto_valido {
        format!("#resultado-{numero}")
    } else {
        match resultado.tipo {
            TipoDoc::Acta | TipoDoc::Cambio
                if segmento_valido(&resultado.id) && !resultado.id.contains('/') =>
            {
                format!("/e/{}/{}", resultado.proyecto, resultado.id)
            }
            TipoDoc::Conversacion => match resultado.id.strip_prefix("conv:") {
                Some(resto) => match resto.split_once(':') {
                    Some((herramienta, sesion))
                        if segmento_valido(herramienta) && segmento_valido(sesion) =>
                    {
                        format!("/c/{herramienta}/{sesion}")
                    }
                    _ => format!("#resultado-{numero}"),
                },
                None => format!("#resultado-{numero}"),
            },
            TipoDoc::Ficha => format!("/p/{}", resultado.proyecto),
            TipoDoc::DocProyecto => format!(
                "/e/{}/{}",
                resultado.proyecto,
                id_documento_para_ruta(&resultado.id)
            ),
            TipoDoc::Idea if segmento_valido(&resultado.id) => {
                format!("/p/{}/idea/{}", resultado.proyecto, resultado.id)
            }
            // Las decisiones comparten una página; cada una tiene su ancla.
            TipoDoc::Decision if segmento_valido(&resultado.id) => {
                format!("/p/{}/decisiones#{}", resultado.proyecto, resultado.id)
            }
            // El id de un componente es `COMP:<proyecto>:<componente>`.
            TipoDoc::Componente => match resultado
                .id
                .strip_prefix(&format!("COMP:{}:", resultado.proyecto))
            {
                Some(componente) if !componente.is_empty() => {
                    format!("/p/{}/componente/{}", resultado.proyecto, segmento_url(componente))
                }
                _ => format!("#resultado-{numero}"),
            },
            TipoDoc::Acta | TipoDoc::Cambio | TipoDoc::Idea | TipoDoc::Decision => {
                format!("#resultado-{numero}")
            }
        }
    };
    ResultadoVista {
        ancla: format!("resultado-{numero}"),
        href,
        id: resultado.id,
        proyecto: resultado.proyecto,
        tipo: tipo_texto(resultado.tipo).into(),
        fecha: resultado.fecha,
        titulo: resultado.titulo,
        fragmento: resultado.fragmento,
    }
}

fn tipo_texto(tipo: TipoDoc) -> &'static str {
    match tipo {
        TipoDoc::Acta => "Acta",
        TipoDoc::Cambio => "Cambio",
        TipoDoc::Ficha => "Ficha",
        TipoDoc::Conversacion => "Conversación",
        TipoDoc::DocProyecto => "Documento de proyecto",
        TipoDoc::Idea => "Idea",
        TipoDoc::Decision => "Decisión",
        TipoDoc::Componente => "Componente",
    }
}
