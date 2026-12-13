use std::sync::Arc;

use askama::Template;
use axum::extract::rejection::FormRejection;
use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::Local;
use serde::Deserialize;

use crate::escriba::selector::ResumenSelector;
use crate::servicio::herramientas::Estado;

use super::EstadoWeb;
use super::comun::{en_bloqueante, error_interno, origen_local, pagina_error, renderizar, volver_a};

#[derive(Deserialize, Default)]
pub(super) struct FormularioPerfil {
    #[serde(default)]
    perfil: String,
}

struct PerfilVista {
    id: String,
    etiqueta: String,
    tipo: &'static str,
    detalle: String,
    api_key_env: String,
    tiene_api_key_env: bool,
    api_key_lista: bool,
    activo: bool,
}

#[derive(Template)]
#[template(path = "escriba.html")]
struct EscribaTemplate {
    titulo: &'static str,
    configurado: bool,
    perfil_activo_nombre: String,
    perfil_activo_id: String,
    perfil_activo_tipo: String,
    tokens_hoy: u64,
    tokens_entrada: u64,
    tokens_salida: u64,
    tope_diario: u64,
    costo_texto: String,
    trabajos_simultaneos: usize,
    pendientes: usize,
    con_error: usize,
    esperando_proveedor: usize,
    perfiles: Vec<PerfilVista>,
}

pub(super) async fn escriba(State(web): State<EstadoWeb>) -> Response {
    let estado: Arc<Estado> = Arc::clone(&web.estado);
    let selector = web.selector_escriba.clone();
    let resumen = selector
        .as_deref()
        .map(|sel| sel.resumen())
        .unwrap_or_else(|| ResumenSelector {
            configurado: false,
            perfil_activo: None,
            perfiles: Vec::new(),
            tope_tokens_diario: 0,
            trabajos_simultaneos: 0,
        });

    let hoy = Local::now().date_naive();
    let datos = match en_bloqueante(move || {
        let uso = estado.indice.uso_del_dia(hoy)?;
        let pendientes = estado.indice.trabajos_pendientes()?;
        let con_error = estado.indice.trabajos_con_error(None)?.len();
        let esperando_proveedor = estado.indice.cantidad_trabajos_esperando_proveedor()?;
        Ok((uso, pendientes, con_error, esperando_proveedor))
    })
    .await
    {
        Ok(datos) => datos,
        Err(error) => return error_interno("escriba", error),
    };

    let (uso, pendientes, con_error, esperando_proveedor) = datos;
    let activo = resumen.perfiles.iter().find(|p| p.activo);
    let perfil_activo_nombre = activo
        .map(|p| p.etiqueta.clone())
        .unwrap_or_else(|| "Sin configurar".to_owned());
    let perfil_activo_id = activo.map(|p| p.id.clone()).unwrap_or_default();
    let perfil_activo_tipo = activo
        .map(|p| p.tipo.to_owned())
        .unwrap_or_else(|| "—".to_owned());
    let costo_texto = match uso.costo_usd {
        Some(costo) => format!("{costo:.4} USD"),
        None => "Sin datos".to_owned(),
    };

    let perfiles = resumen
        .perfiles
        .into_iter()
        .map(|p| PerfilVista {
            id: p.id,
            etiqueta: p.etiqueta,
            tipo: p.tipo,
            detalle: p.detalle,
            tiene_api_key_env: p.api_key_env.is_some(),
            api_key_env: p.api_key_env.unwrap_or_default(),
            api_key_lista: p.api_key_lista,
            activo: p.activo,
        })
        .collect();

    renderizar(EscribaTemplate {
        titulo: "Escriba",
        configurado: resumen.configurado,
        perfil_activo_nombre,
        perfil_activo_id,
        perfil_activo_tipo,
        tokens_hoy: uso.tokens_entrada.saturating_add(uso.tokens_salida),
        tokens_entrada: uso.tokens_entrada,
        tokens_salida: uso.tokens_salida,
        tope_diario: resumen.tope_tokens_diario,
        costo_texto,
        trabajos_simultaneos: resumen.trabajos_simultaneos,
        pendientes,
        con_error,
        esperando_proveedor,
        perfiles,
    })
}

pub(super) async fn cambiar_perfil(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    formulario: Result<Form<FormularioPerfil>, FormRejection>,
) -> Response {
    if !origen_local(&encabezados) {
        return pagina_error(
            StatusCode::FORBIDDEN,
            "La petición no viene de una página de esta biblioteca.",
        );
    }
    let Form(datos) = match formulario {
        Ok(datos) => datos,
        Err(_) => {
            return pagina_error(
                StatusCode::BAD_REQUEST,
                "No se pudo leer el perfil solicitado.",
            );
        }
    };
    let Some(selector) = web.selector_escriba else {
        return pagina_error(
            StatusCode::BAD_REQUEST,
            "El escriba no está configurado en esta vista.",
        );
    };
    let id = datos.perfil.trim();
    if id.is_empty() || selector.seleccionar(id).is_err() {
        return pagina_error(
            StatusCode::BAD_REQUEST,
            "El perfil solicitado no existe o el escriba no está configurado.",
        );
    }
    volver_a("/escriba")
}
