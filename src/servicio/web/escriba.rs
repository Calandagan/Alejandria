use std::sync::Arc;

use askama::Template;
use axum::extract::rejection::FormRejection;
use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::Local;
use serde::Deserialize;

use crate::config::Idioma;
use crate::escriba::selector::ResumenSelector;
use crate::indice::TipoTrabajo;
use crate::proyectos::cargar_proyectos;
use crate::reconstruccion::{self, EstadoReconstruccion};
use crate::servicio::herramientas::Estado;

use super::comun::{en_bloqueante, error_interno, origen_local, pagina_error, renderizar, volver_a};
use super::{EstadoWeb, idioma_peticion};

const MAX_TRABAJOS_ERROR_VISIBLES: usize = 50;

#[derive(Deserialize, Default)]
pub(super) struct FormularioPerfil {
    #[serde(default)]
    perfil: String,
}

#[derive(Deserialize, Default)]
pub(super) struct FormularioReintento {
    #[serde(default)]
    objetivo: String,
    #[serde(default)]
    proyecto: String,
    #[serde(default)]
    volver: String,
}

#[derive(Deserialize, Default)]
pub(super) struct FormularioIdiomaEscriba {
    #[serde(default)]
    idioma: String,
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

pub(super) struct ReconstruccionVista {
    pub(super) slug: String,
    pub(super) nombre: String,
    pub(super) terminada: bool,
    pub(super) lotes_leidos: usize,
    pub(super) lotes_totales: usize,
    pub(super) objetivos_armados: usize,
    pub(super) objetivos_totales: usize,
    pub(super) progreso_actual: usize,
    pub(super) progreso_total: usize,
    pub(super) tokens_usados: u64,
    pub(super) presupuesto_tokens: u64,
    pub(super) detenidos: usize,
    pub(super) omitidos: Vec<String>,
}

pub(super) fn reconstruccion_vista(
    nombre: String,
    estado: EstadoReconstruccion,
) -> ReconstruccionVista {
    let progreso_total = estado
        .lotes_totales
        .saturating_add(estado.objetivos_totales)
        .max(1);
    let progreso_actual = if estado.terminada {
        progreso_total
    } else {
        estado
            .lotes_leidos
            .saturating_add(estado.objetivos_armados)
            .min(progreso_total)
    };
    ReconstruccionVista {
        slug: estado.slug,
        nombre,
        terminada: estado.terminada,
        lotes_leidos: estado.lotes_leidos,
        lotes_totales: estado.lotes_totales,
        objetivos_armados: estado.objetivos_armados,
        objetivos_totales: estado.objetivos_totales,
        progreso_actual,
        progreso_total,
        tokens_usados: estado.tokens_usados,
        presupuesto_tokens: estado.presupuesto_tokens,
        detenidos: estado.detenidos,
        omitidos: estado.omitidos,
    }
}

struct TrabajoErrorVista {
    proyecto: String,
    tipo: &'static str,
    objetivo: String,
    intentos: u32,
    error: String,
}

#[derive(Template)]
#[template(path = "escriba.html")]
struct EscribaTemplate {
    titulo: &'static str,
    en: bool,
    configurado: bool,
    idioma_escriba_en: bool,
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
    hay_prueba: bool,
    prueba_ok: bool,
    prueba_perfil: String,
    prueba_duracion_ms: u64,
    prueba_tokens_entrada: u64,
    prueba_tokens_salida: u64,
    prueba_detalle: String,
    perfiles: Vec<PerfilVista>,
    reconstrucciones: Vec<ReconstruccionVista>,
    trabajos_error: Vec<TrabajoErrorVista>,
}

fn nombre_tipo_trabajo(tipo: TipoTrabajo, en: bool) -> &'static str {
    match (tipo, en) {
        (TipoTrabajo::ProcesarActa, true) => "session record",
        (TipoTrabajo::ProcesarActa, false) => "acta",
        (TipoTrabajo::Ficha, true) => "card",
        (TipoTrabajo::Ficha, false) => "ficha",
        (TipoTrabajo::ReconstruirLectura, true) => "rebuild read",
        (TipoTrabajo::ReconstruirLectura, false) => "lectura reconstrucción",
        (TipoTrabajo::ReconstruirArmado, true) => "rebuild assemble",
        (TipoTrabajo::ReconstruirArmado, false) => "armado reconstrucción",
        (TipoTrabajo::ActualizarComponente, true) => "component update",
        (TipoTrabajo::ActualizarComponente, false) => "actualizar componente",
    }
}

pub(super) async fn escriba(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
) -> Response {
    let en = idioma_peticion(&encabezados, web.idioma_defecto) == Idioma::En;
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
            idioma_escriba: web.idioma_defecto,
            ultima_prueba: None,
        });

    let hoy = Local::now().date_naive();
    let datos = match en_bloqueante(move || {
        let uso = estado.indice.uso_del_dia(hoy)?;
        let pendientes = estado.indice.trabajos_pendientes()?;
        let errores = estado.indice.trabajos_con_error(None)?;
        let esperando_proveedor = estado.indice.cantidad_trabajos_esperando_proveedor()?;
        let mut reconstrucciones = Vec::new();
        if let Some(datos_raiz) = estado.biblioteca.raiz().parent() {
            for proyecto in cargar_proyectos(estado.biblioteca.raiz())? {
                if let Some(rec) =
                    reconstruccion::estado_estructurado(&estado.indice, datos_raiz, &proyecto.slug)?
                {
                    reconstrucciones.push(reconstruccion_vista(proyecto.nombre, rec));
                }
            }
        }
        Ok((uso, pendientes, errores, esperando_proveedor, reconstrucciones))
    })
    .await
    {
        Ok(datos) => datos,
        Err(error) => return error_interno("escriba", error),
    };

    let (uso, pendientes, errores, esperando_proveedor, reconstrucciones) = datos;
    let con_error = errores.len();
    let trabajos_error = errores
        .into_iter()
        .take(MAX_TRABAJOS_ERROR_VISIBLES)
        .map(|(trabajo, error)| TrabajoErrorVista {
            proyecto: trabajo.proyecto,
            tipo: nombre_tipo_trabajo(trabajo.tipo, en),
            objetivo: trabajo.objetivo,
            intentos: trabajo.intentos,
            error,
        })
        .collect();

    let activo = resumen.perfiles.iter().find(|p| p.activo);
    let perfil_activo_nombre = activo
        .map(|p| p.etiqueta.clone())
        .unwrap_or_else(|| {
            if en {
                "Not configured".to_owned()
            } else {
                "Sin configurar".to_owned()
            }
        });
    let perfil_activo_id = activo.map(|p| p.id.clone()).unwrap_or_default();
    let perfil_activo_tipo = activo
        .map(|p| p.tipo.to_owned())
        .unwrap_or_else(|| "—".to_owned());
    let costo_texto = match uso.costo_usd {
        Some(costo) => format!("{costo:.4} USD"),
        None if en => "No cost data".to_owned(),
        None => "Sin datos".to_owned(),
    };

    let (
        hay_prueba,
        prueba_ok,
        prueba_perfil,
        prueba_duracion_ms,
        prueba_tokens_entrada,
        prueba_tokens_salida,
        prueba_detalle,
    ) = match resumen.ultima_prueba {
        Some(prueba) => (
            true,
            prueba.ok,
            prueba.perfil_id,
            prueba.duracion_ms,
            prueba.tokens_entrada,
            prueba.tokens_salida,
            prueba.detalle,
        ),
        None => (false, false, String::new(), 0, 0, 0, String::new()),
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
        titulo: if en { "Scribe" } else { "Escriba" },
        en,
        configurado: resumen.configurado,
        idioma_escriba_en: resumen.idioma_escriba == Idioma::En,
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
        hay_prueba,
        prueba_ok,
        prueba_perfil,
        prueba_duracion_ms,
        prueba_tokens_entrada,
        prueba_tokens_salida,
        prueba_detalle,
        perfiles,
        reconstrucciones,
        trabajos_error,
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

pub(super) async fn cambiar_idioma_escriba(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    formulario: Result<Form<FormularioIdiomaEscriba>, FormRejection>,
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
                "No se pudo leer el idioma solicitado.",
            );
        }
    };
    let Some(idioma) = Idioma::desde_codigo(&datos.idioma) else {
        return pagina_error(
            StatusCode::BAD_REQUEST,
            "El idioma solicitado para el escriba no es válido.",
        );
    };
    let Some(selector) = web.selector_escriba else {
        return pagina_error(
            StatusCode::BAD_REQUEST,
            "El escriba no está configurado en esta vista.",
        );
    };
    if let Err(error) = en_bloqueante(move || selector.cambiar_idioma_escriba(idioma)).await {
        return error_interno("cambiar idioma del escriba", error);
    }
    volver_a("/escriba")
}

pub(super) async fn probar_perfil(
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
                "No se pudo leer el perfil a probar.",
            );
        }
    };
    let Some(selector) = web.selector_escriba else {
        return pagina_error(
            StatusCode::BAD_REQUEST,
            "El escriba no está configurado en esta vista.",
        );
    };
    let id = datos.perfil.trim().to_owned();
    if id.is_empty() {
        return pagina_error(StatusCode::BAD_REQUEST, "Falta el perfil a probar.");
    }
    match en_bloqueante(move || selector.probar_perfil(&id)).await {
        Ok(_) => volver_a("/escriba"),
        Err(_) => pagina_error(
            StatusCode::BAD_REQUEST,
            "El perfil solicitado no existe.",
        ),
    }
}

pub(super) async fn reintentar_trabajos(
    State(web): State<EstadoWeb>,
    encabezados: HeaderMap,
    formulario: Result<Form<FormularioReintento>, FormRejection>,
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
                "No se pudo leer la solicitud de reintento.",
            );
        }
    };
    let estado = Arc::clone(&web.estado);
    let objetivo = datos.objetivo.trim().to_owned();
    let proyecto = datos.proyecto.trim().to_owned();
    let destino = destino_reintento(&datos.volver);
    if let Err(error) = en_bloqueante(move || {
        let obj = (!objetivo.is_empty() && objetivo != "todos").then_some(objetivo.as_str());
        let proy = (!proyecto.is_empty()).then_some(proyecto.as_str());
        estado.indice.reintentar_trabajos_de(obj, proy).map(|_| ())
    })
    .await
    {
        return error_interno("reintentar trabajos", error);
    }
    volver_a(&destino)
}

fn destino_reintento(volver: &str) -> String {
    let limpia = volver.trim();
    if let Some(slug) = limpia.strip_prefix("/p/")
        && !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return format!("/p/{slug}");
    }
    "/escriba".to_owned()
}
