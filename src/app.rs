use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};

use crate::biblioteca::Biblioteca;
use crate::config::{Config, Idioma};
use crate::conversaciones::{
    self, Lector, LectorAntigravity, LectorClaudeCode, LectorCodex, LectorOpenCode,
};
use crate::escriba::{Escriba, proveedor::Proveedor, selector::SelectorProveedor};
use crate::indice::Indice;
use crate::proyectos::cargar_proyectos;
use crate::secretos::{Exclusiones, Filtro};
use crate::servicio::herramientas::{
    Estado, doc_de_acta, doc_de_cambio, doc_de_componente, doc_de_decision, doc_de_ficha,
    doc_de_idea,
};
use crate::servicio::{
    mcp::ruta_mcp,
    web::{ruta_web, ruta_web_con_opciones},
};
use crate::vigilante::{LECTOR_DOCUMENTOS, Vigilante};

pub struct App {
    pub estado: Arc<Estado>,
    pub vigilante: Arc<Vigilante>,
    pub escriba: Arc<Escriba>,
}

/// Abre cada componente una vez y comparte clones de la biblioteca con su bloqueo de escritura.
pub fn armar(
    config: &Config,
    raiz: &Path,
    hogar: &Path,
    proveedor: Arc<dyn Proveedor>,
) -> Result<App> {
    let datos = config.resolver(raiz, hogar, &config.rutas.datos);
    fs::create_dir_all(&datos)
        .with_context(|| format!("crear la carpeta de datos {}", datos.display()))?;

    let filtro = Arc::new(Filtro::nuevo());
    let exclusiones = Exclusiones::desde(&config.exclusiones.patrones, hogar)?;
    let biblioteca = Biblioteca::abrir(&datos.join("biblioteca"), filtro.clone())?;
    let proyectos = cargar_proyectos(biblioteca.raiz())?;

    let estado = Arc::new(Estado {
        biblioteca: biblioteca.clone(),
        indice: Indice::abrir(&datos.join("indice.db"))?,
        filtro: filtro.clone(),
        exclusiones: exclusiones.clone(),
    });

    let raiz_codex = config.resolver(raiz, hogar, &config.fuentes.codex);
    let mut lectores: Vec<Box<dyn Lector>> = vec![
        Box::new(LectorClaudeCode {
            raiz: config.resolver(raiz, hogar, &config.fuentes.claude_code),
        }),
        Box::new(LectorCodex {
            // Codex guarda las sesiones archivadas junto a la carpeta de sesiones.
            archivadas: raiz_codex
                .parent()
                .map(|padre| padre.join("archived_sessions")),
            raiz: raiz_codex,
            dias: config.vigilante.dias_codex,
        }),
    ];
    if let Some(base) = &config.fuentes.opencode {
        lectores.push(Box::new(LectorOpenCode {
            base: config.resolver(raiz, hogar, base),
        }));
    }
    if let Some(origen) = &config.fuentes.antigravity {
        lectores.push(Box::new(LectorAntigravity {
            raiz: config.resolver(raiz, hogar, origen),
        }));
    }
    let vigilante = Arc::new(Vigilante {
        biblioteca: biblioteca.clone(),
        indice: Indice::abrir(&datos.join("indice.db"))?,
        filtro: filtro.clone(),
        exclusiones: exclusiones.clone(),
        lectores,
        config: config.clone(),
        datos: datos.clone(),
    });

    let escriba = Arc::new(Escriba {
        biblioteca,
        indice: Indice::abrir(&datos.join("indice.db"))?,
        proyectos,
        proveedor,
        tope_tokens_diario: config
            .escriba
            .as_ref()
            .map(|escriba| escriba.tope_tokens_diario)
            .unwrap_or(2_000_000),
        trabajos_simultaneos: config
            .escriba
            .as_ref()
            .map(|escriba| escriba.trabajos_simultaneos)
            .unwrap_or(1),
        avance: Mutex::new(()),
        exclusiones,
        datos,
        idioma: config.idioma,
    });

    Ok(App {
        estado,
        vigilante,
        escriba,
    })
}

/// Reconstruye el índice derivado desde la biblioteca, sus copias y los documentos de proyectos.
pub fn reindexar(app: &App) -> Result<usize> {
    app.estado.indice.borrar_todo()?;
    // La pasada de documentos usa firmas de lectura para evitar trabajo repetido; se invalidan
    // aquí porque el índice se acaba de borrar y necesita leer de nuevo los archivos.
    app.vigilante.indice.borrar_lecturas(LECTOR_DOCUMENTOS)?;

    let proyectos = cargar_proyectos(app.estado.biblioteca.raiz())?;
    let mut cantidad = 0;
    for proyecto in &proyectos {
        for acta in app.estado.biblioteca.listar_actas(&proyecto.slug)? {
            app.estado.indice.indexar(&doc_de_acta(&acta))?;
            cantidad += 1;
        }
        for (cambio, cuerpo) in app.estado.biblioteca.listar_cambios(&proyecto.slug)? {
            app.estado
                .indice
                .indexar(&doc_de_cambio(&cambio, &cuerpo))?;
            app.estado.indice.registrar_archivos(
                &cambio.id,
                &cambio.proyecto,
                &cambio.archivos,
                &cambio.fecha.to_rfc3339(),
            )?;
            cantidad += 1;
        }
        if let Some(ficha) = app.estado.biblioteca.leer_ficha(&proyecto.slug)? {
            app.estado
                .indice
                .indexar(&doc_de_ficha(&proyecto.slug, &ficha))?;
            cantidad += 1;
        }
        for (idea, cuerpo) in app.estado.biblioteca.listar_ideas(&proyecto.slug)? {
            app.estado.indice.indexar(&doc_de_idea(&idea, &cuerpo))?;
            cantidad += 1;
        }
        for (decision, cuerpo) in app.estado.biblioteca.listar_decisiones(&proyecto.slug)? {
            app.estado.indice.indexar(&doc_de_decision(&decision, &cuerpo))?;
            cantidad += 1;
        }
        for (pagina, cuerpo) in app.estado.biblioteca.listar_componentes(&proyecto.slug)? {
            app.estado.indice.indexar(&doc_de_componente(&pagina, &cuerpo))?;
            cantidad += 1;
        }

        let copias = app
            .estado
            .biblioteca
            .raiz()
            .join(&proyecto.slug)
            .join("conversaciones");
        for lector in &app.vigilante.lectores {
            for (ruta, _) in conversaciones::listar_copias(&copias, lector.herramienta())? {
                let (encabezado, cuerpo) = conversaciones::leer_copia(&ruta)?;
                app.estado
                    .indice
                    .indexar(&conversaciones::doc_de_copia(&encabezado, &cuerpo))?;
                cantidad += 1;
            }
        }
    }
    cantidad += app.vigilante.pasada_documentos()?;
    Ok(cantidad)
}

/// Une la web y MCP bajo la misma validación de host, origen y token.
pub fn router(estado: Arc<Estado>, token: Option<String>, puerto: u16) -> Router {
    router_con_opciones(estado, None, Idioma::Es, token, puerto)
}

/// Igual que `router`, exponiendo también la página de selección de modelo del escriba.
pub fn router_con_selector(
    estado: Arc<Estado>,
    selector_escriba: Option<Arc<SelectorProveedor>>,
    token: Option<String>,
    puerto: u16,
) -> Router {
    router_con_opciones(estado, selector_escriba, Idioma::Es, token, puerto)
}

/// Une MCP y Web UI configurando selector de escriba e idioma por defecto.
pub fn router_con_opciones(
    estado: Arc<Estado>,
    selector_escriba: Option<Arc<SelectorProveedor>>,
    idioma_defecto: Idioma,
    token: Option<String>,
    puerto: u16,
) -> Router {
    let web = if selector_escriba.is_some() || idioma_defecto != Idioma::Es {
        ruta_web_con_opciones(estado.clone(), selector_escriba, idioma_defecto)
    } else {
        ruta_web(estado.clone())
    };
    let hosts = Arc::new([
        format!("127.0.0.1:{puerto}"),
        format!("localhost:{puerto}"),
        format!("[::1]:{puerto}"),
    ]);
    ruta_mcp(estado)
        .merge(web)
        .layer(middleware::from_fn_with_state(token, validar_token))
        .layer(middleware::from_fn_with_state(hosts, validar_host_origen))
}

async fn validar_token(
    State(token): State<Option<String>>,
    solicitud: Request,
    siguiente: Next,
) -> Response {
    if let Some(token) = token {
        let esperado = format!("Bearer {token}");
        let valido = solicitud
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|valor| valor.to_str().ok())
            .is_some_and(|recibido| igual_tiempo_constante(recibido.as_bytes(), esperado.as_bytes()));
        if !valido {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    siguiente.run(solicitud).await
}

fn igual_tiempo_constante(a: &[u8], b: &[u8]) -> bool {
    let mut diferencia = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diferencia |= usize::from(x ^ y);
    }
    diferencia == 0
}

async fn validar_host_origen(
    State(hosts_permitidos): State<Arc<[String; 3]>>,
    solicitud: Request,
    siguiente: Next,
) -> Response {
    if !host_origen_validos(solicitud.headers(), hosts_permitidos.as_slice()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    siguiente.run(solicitud).await
}

fn host_origen_validos(encabezados: &HeaderMap, hosts_permitidos: &[String]) -> bool {
    let hosts = encabezados.get_all(header::HOST);
    if hosts.iter().count() != 1 {
        return false;
    }
    let Some(host) = hosts.iter().next().and_then(|valor| valor.to_str().ok()) else {
        return false;
    };
    if !hosts_permitidos
        .iter()
        .any(|permitido| host.eq_ignore_ascii_case(permitido))
    {
        return false;
    }

    let origenes = encabezados.get_all(header::ORIGIN);
    if origenes.iter().count() > 1 {
        return false;
    }
    let Some(origen) = origenes.iter().next() else {
        return true;
    };
    let Ok(origen) = origen.to_str() else {
        return false;
    };
    origen.strip_prefix("http://").is_some_and(|origen| {
        hosts_permitidos
            .iter()
            .any(|host| origen.eq_ignore_ascii_case(host))
    })
}
