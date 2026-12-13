use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;

use crate::config::Idioma;
use crate::conversaciones::{leer_copia, numero_de_ancla};
use crate::indice::TipoDoc;

use super::comun::{
    en_bloqueante, error_interno, no_encontrado, proyecto_registrado, renderizar, segmento_valido,
};
use super::{EstadoWeb, idioma_peticion};

struct MensajeVista {
    ancla: String,
    encabezado: String,
    texto: String,
}

#[derive(Template)]
#[template(path = "conversacion.html")]
struct ConversacionTemplate {
    titulo: String,
    en: bool,
    proyecto: String,
    slug: String,
    herramienta: String,
    sesion: String,
    mensajes: Vec<MensajeVista>,
    sin_mensajes: bool,
}

pub(super) async fn conversacion(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    Path((herramienta, sesion)): Path<(String, String)>,
) -> Response {
    if !segmento_valido(&herramienta) || !segmento_valido(&sesion) {
        return no_encontrado().await;
    }
    let en = idioma_peticion(&encabezados, web.idioma_defecto) == Idioma::En;
    let estado = Arc::clone(&web.estado);
    let herramienta_buscada = herramienta.clone();
    let sesion_buscada = sesion.clone();
    let datos = en_bloqueante(move || {
        let id = format!("conv:{herramienta_buscada}:{sesion_buscada}");
        let Some(documento) = estado.indice.obtener(&id)? else {
            return Ok(None);
        };
        if documento.tipo != TipoDoc::Conversacion || !segmento_valido(&documento.proyecto) {
            return Ok(None);
        }
        let Some(proyecto) = proyecto_registrado(&estado, &documento.proyecto)? else {
            return Ok(None);
        };
        let ruta = estado
            .biblioteca
            .raiz()
            .join(&proyecto.slug)
            .join("conversaciones")
            .join(&herramienta_buscada)
            .join(format!("{sesion_buscada}.md"));
        let (encabezado, cuerpo) = leer_copia(&ruta)?;
        if encabezado.proyecto != proyecto.slug
            || encabezado.herramienta != herramienta_buscada
            || encabezado.sesion != sesion_buscada
        {
            return Ok(None);
        }
        Ok(Some((proyecto, cuerpo)))
    })
    .await;
    match datos {
        Ok(Some((proyecto, cuerpo))) => {
            let mensajes = mensajes_vista(&cuerpo);
            let sin_mensajes = mensajes.is_empty();
            renderizar(ConversacionTemplate {
                titulo: if en {
                    format!("Conversation {herramienta}/{sesion}")
                } else {
                    format!("Conversación {herramienta}/{sesion}")
                },
                en,
                proyecto: proyecto.nombre,
                slug: proyecto.slug,
                herramienta,
                sesion,
                mensajes,
                sin_mensajes,
            })
        }
        Ok(None) => no_encontrado().await,
        Err(error) => error_interno("conversación", error),
    }
}

fn mensajes_vista(cuerpo: &str) -> Vec<MensajeVista> {
    let mut mensajes: Vec<MensajeVista> = Vec::new();
    for linea in cuerpo.split_inclusive('\n') {
        if let Some(numero) = numero_de_ancla(linea)
            && numero > 0
            && let Some((_, encabezado)) = linea.split_once(" · ")
        {
            mensajes.push(MensajeVista {
                ancla: format!("m{numero}"),
                encabezado: encabezado.trim().to_owned(),
                texto: String::new(),
            });
        } else if let Some(mensaje) = mensajes.last_mut() {
            mensaje.texto.push_str(linea);
        }
    }
    for mensaje in &mut mensajes {
        mensaje.texto = mensaje.texto.trim_end().to_owned();
    }
    mensajes
}


#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn un_encabezado_citado_permanece_en_el_mensaje() {
        let cuerpo = concat!(
            "### m1 · usuario · 2026-12-05T12:00:00Z\n",
            "### m2 · usuario · x\n",
            "### m2 · otro · 2026-12-05T12:00:00Z\n",
            "### m2 · asistente · 2026-12-05T12:01:00Z\n",
            "Respuesta"
        );
        let mensajes = mensajes_vista(cuerpo);
        assert_eq!(mensajes.len(), 2);
        assert_eq!(mensajes[0].ancla, "m1");
        assert_eq!(mensajes[1].ancla, "m2");
        assert_eq!(
            mensajes[0].texto,
            "### m2 · usuario · x\n### m2 · otro · 2026-12-05T12:00:00Z"
        );
        assert_eq!(mensajes[1].texto, "Respuesta");
    }
}
