use std::sync::Arc;

use anyhow::Result;
use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;

use crate::indice::{DocIndexado, TipoDoc};
use crate::modelo::{Acta, Cambio, id_cambio_de_acta};
use crate::servicio::herramientas::{
    Estado, agente_visible, detalle_verificacion, estado_conversacion, resumen_verificacion,
    titulo_de_acta,
};

use super::comun::{
    en_bloqueante, error_interno, no_encontrado, proyecto_registrado, renderizar, segmento_valido,
};

/// Una fuente citada, con su enlace cuando apunta a un mensaje de una conversación.
pub(super) struct FuenteVista {
    pub(super) texto: String,
    pub(super) enlace: String,
    pub(super) vinculada: bool,
}

/// Una línea del detalle de la verificación: su texto y su fuente, enlazada si la fuente ya
/// sabe enlazarse (un mensaje de una conversación).
pub(super) struct DetalleVerificacionVista {
    pub(super) texto: String,
    pub(super) fuente: String,
    pub(super) enlace: String,
    pub(super) vinculada: bool,
}

#[derive(Template)]
#[template(
    source = r#"{% extends "entrada.html" %}
{% block contenido %}
  {{ super() }}
  {% if !conversacion.is_empty() %}
    <section>
      <h2>Conversación</h2>
      <div class="cuerpo">{{ conversacion }}</div>
    </section>
  {% endif %}
{% endblock %}"#,
    ext = "html"
)]
struct EntradaTemplate {
    titulo: String,
    slug: String,
    id: String,
    tipo: String,
    fecha: String,
    agente: String,
    que_hice: String,
    por_que: String,
    verificacion: String,
    verificacion_detalle: Vec<DetalleVerificacionVista>,
    conversacion: &'static str,
    pendiente: String,
    archivos: String,
    ideas: String,
    cuerpo: String,
    fuentes: Vec<FuenteVista>,
}

pub(super) async fn entrada(
    State(estado): State<Arc<Estado>>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    if !segmento_valido(&slug) || !segmento_valido(&id) || id.len() > 4096 {
        return no_encontrado().await;
    }
    let id_documento = id.strip_prefix("doc-").and_then(decodificar_id);
    let id_de_entrada = id.len() > 2 && (id.starts_with("A-") || id.starts_with("C-"));
    if !id_de_entrada && id_documento.is_none() {
        return no_encontrado().await;
    }
    let datos = en_bloqueante(move || {
        if proyecto_registrado(&estado, &slug)?.is_none() {
            return Ok(None);
        }
        if id.starts_with("A-") {
            let acta = estado
                .biblioteca
                .listar_actas(&slug)?
                .into_iter()
                .find(|acta| acta.id == id);
            Ok(acta.map(|acta| vista_de_acta(&acta, &slug)))
        } else if id.starts_with("C-") {
            let cambio = estado
                .biblioteca
                .listar_cambios(&slug)?
                .into_iter()
                .find(|(cambio, _)| cambio.id == id);
            let Some((cambio, cuerpo)) = cambio else {
                return Ok(None);
            };
            let acta = acta_del_cambio(&estado, &cambio, &slug)?;
            let ideas = acta.as_ref().map(|acta| acta.ideas.clone()).unwrap_or_default();
            Ok(Some(vista_de_cambio(&cambio, cuerpo, &slug, ideas, acta.as_ref())))
        } else if let Some(id_documento) = id_documento {
            let documento = estado.indice.obtener(&id_documento)?;
            Ok(documento
                .filter(|documento| documento.tipo == TipoDoc::DocProyecto && documento.proyecto == slug)
                .map(|documento| vista_de_documento(&documento, &slug)))
        } else {
            Ok(None)
        }
    })
    .await;
    match datos {
        Ok(Some(datos)) => renderizar(datos),
        Ok(None) => no_encontrado().await,
        Err(error) => error_interno("entrada", error),
    }
}

fn vista_de_acta(acta: &Acta, slug: &str) -> EntradaTemplate {
    EntradaTemplate {
        titulo: titulo_de_acta(acta),
        slug: slug.into(),
        id: acta.id.clone(),
        tipo: "Acta · Pendiente de procesar".into(),
        fecha: acta.fecha.format("%Y-%m-%d %H:%M UTC").to_string(),
        agente: agente_visible(&acta.agente, Some(&acta.cliente_mcp)),
        que_hice: acta.que_hice.clone(),
        por_que: valor_o_mensaje(&acta.por_que, "No se registró un motivo adicional."),
        verificacion: valor_o_mensaje(&acta.verificacion_declarada, "Sin verificación registrada."),
        verificacion_detalle: Vec::new(),
        conversacion: "",
        pendiente: valor_o_mensaje(&acta.pendiente, "No hay pendientes registrados."),
        archivos: valor_o_mensaje(&acta.archivos_declarados.join("\n"), "Sin archivos declarados."),
        ideas: valor_o_mensaje(&acta.ideas, "Sin ideas registradas."),
        cuerpo: String::new(),
        fuentes: Vec::new(),
    }
}

fn acta_del_cambio(estado: &Estado, cambio: &Cambio, slug: &str) -> Result<Option<Acta>> {
    let actas = estado.biblioteca.listar_actas(slug)?;
    let acta_explicita = cambio
        .acta_id
        .as_deref()
        .and_then(|id| actas.iter().find(|acta| acta.id == id));
    // Los cambios anteriores pueden compartir el sufijo sin declarar el id del acta.
    let acta = acta_explicita.or_else(|| {
        actas.iter().find(|acta| id_cambio_de_acta(&acta.id) == cambio.id)
    });
    Ok(acta.cloned())
}

fn vista_de_cambio(
    cambio: &Cambio,
    cuerpo: String,
    slug: &str,
    ideas: String,
    acta: Option<&Acta>,
) -> EntradaTemplate {
    let verificacion = resumen_verificacion(&cambio.verificacion);
    EntradaTemplate {
        titulo: cambio.titulo.clone(),
        slug: slug.into(),
        id: cambio.id.clone(),
        tipo: "Cambio".into(),
        fecha: cambio.fecha.format("%Y-%m-%d %H:%M UTC").to_string(),
        agente: agente_visible(&cambio.agente, acta.map(|acta| acta.cliente_mcp.as_str())),
        que_hice: acta.map(|acta| acta.que_hice.clone()).unwrap_or_else(|| cambio.titulo.clone()),
        por_que: acta
            .map(|acta| valor_o_mensaje(&acta.por_que, "No se registró un motivo adicional."))
            .unwrap_or_else(|| "No aplica para esta entrada.".into()),
        verificacion: valor_o_mensaje(&verificacion, "Sin verificación registrada."),
        verificacion_detalle: detalle_verificacion(&cambio.verificacion.pruebas)
            .into_iter()
            .map(|linea| {
                let fuente = fuente_vista(&linea.fuente);
                DetalleVerificacionVista {
                    texto: linea.texto,
                    fuente: linea.fuente,
                    enlace: fuente.enlace,
                    vinculada: fuente.vinculada,
                }
            })
            .collect(),
        conversacion: estado_conversacion(
            cambio.conversacion_no_identificada, cambio.conversacion_pudo_quedar_incompleta,
        ),
        pendiente: valor_o_mensaje(&cambio.pendiente, "No hay pendientes registrados."),
        archivos: valor_o_mensaje(
            &cambio
                .archivos
                .iter()
                .map(|archivo| archivo.ruta.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            "Sin archivos declarados.",
        ),
        ideas: ideas.trim().to_owned(),
        cuerpo,
        fuentes: cambio
            .fuentes
            .iter()
            .map(|referencia| fuente_vista(referencia))
            .collect(),
    }
}

fn vista_de_documento(documento: &DocIndexado, slug: &str) -> EntradaTemplate {
    EntradaTemplate {
        titulo: documento.titulo.clone(),
        slug: slug.into(),
        id: documento.id.clone(),
        tipo: "Documento del proyecto".into(),
        fecha: documento.fecha.clone(),
        agente: documento.agente.as_deref().unwrap_or("Biblioteca").into(),
        que_hice: documento.titulo.clone(),
        por_que: "No aplica a un documento de proyecto.".into(),
        verificacion: "No aplica a un documento de proyecto.".into(),
        verificacion_detalle: Vec::new(),
        conversacion: "",
        pendiente: "Sin pendientes asociados.".into(),
        archivos: documento.ruta.clone(),
        ideas: "Sin ideas registradas.".into(),
        cuerpo: documento.cuerpo.clone(),
        fuentes: Vec::new(),
    }
}

pub(super) fn fuente_vista(referencia: &str) -> FuenteVista {
    if let Some(referencia) = referencia.strip_prefix("conv:")
        && let Some((referencia_sesion, numero)) = referencia.rsplit_once("#m")
        && let Some((herramienta, sesion)) = referencia_sesion.split_once(':')
        && segmento_valido(herramienta)
        && segmento_valido(sesion)
        && !numero.is_empty()
        && numero.chars().all(|caracter| caracter.is_ascii_digit())
        && let Ok(numero_normalizado) = numero.parse::<usize>()
        && numero_normalizado > 0
    {
        let numero = numero_normalizado;
        return FuenteVista {
            texto: format!("Mensaje {numero} de la conversación {sesion} ({herramienta})"),
            enlace: format!("/c/{herramienta}/{sesion}#m{numero}"),
            vinculada: true,
        };
    }
    let texto = if let Some(id) = referencia.strip_prefix("acta:") {
        format!("Acta {id}")
    } else if let Some(ruta) = referencia.strip_prefix("doc:") {
        format!("Documento {ruta}")
    } else {
        referencia.to_owned()
    };
    FuenteVista {
        texto,
        enlace: String::new(),
        vinculada: false,
    }
}

pub(super) fn id_documento_para_ruta(id: &str) -> String {
    let mut codificado = String::with_capacity(id.len().saturating_mul(2) + 4);
    codificado.push_str("doc-");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in id.bytes() {
        codificado.push(HEX[(byte >> 4) as usize] as char);
        codificado.push(HEX[(byte & 0x0f) as usize] as char);
    }
    codificado
}

fn decodificar_id(codificado: &str) -> Option<String> {
    if codificado.is_empty() || codificado.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(codificado.len() / 2);
    for par in codificado.as_bytes().chunks_exact(2) {
        let alto = hex_valor(par[0])?;
        let bajo = hex_valor(par[1])?;
        bytes.push((alto << 4) | bajo);
    }
    String::from_utf8(bytes).ok()
}

fn hex_valor(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn valor_o_mensaje(valor: &str, mensaje: &str) -> String {
    if valor.trim().is_empty() {
        mensaje.into()
    } else {
        valor.to_owned()
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn fuente_de_conversacion_identifica_el_mensaje() {
        let fuente = fuente_vista("conv:codex:s1#m03");
        assert!(fuente.vinculada);
        assert_eq!(fuente.enlace, "/c/codex/s1#m3");
        assert_eq!(fuente.texto, "Mensaje 3 de la conversación s1 (codex)");
    }

    #[test]
    fn fuentes_invalidas_no_enlazan() {
        for referencia in ["conv:codex:..#m3", "conv:codex:s1#m0", "conv:codex:s1#mX"] {
            let fuente = fuente_vista(referencia);
            assert!(!fuente.vinculada);
            assert_eq!(fuente.texto, referencia);
        }
    }

    #[test]
    fn alias_hexadecimal_conserva_el_id_utf8() {
        let id = "doc:guía.md";
        let alias = id_documento_para_ruta(id);
        assert_eq!(alias, "doc-646f633a6775c3ad612e6d64");
        assert_eq!(decodificar_id(&alias[4..]).as_deref(), Some(id));
    }

    #[test]
    fn alias_hexadecimal_rechaza_formato_invalido() {
        for hex in ["", "zz", "1", "6F", "ff"] {
            assert_eq!(decodificar_id(hex), None, "{hex}");
        }
    }
}
