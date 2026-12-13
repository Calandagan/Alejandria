use std::sync::Arc;

use rmcp::{
    RoleServer, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::herramientas::{
    self, Estado, ParamsActa,
};
use crate::indice::{Consulta, TipoDoc};
use crate::secretos::Filtro;

#[derive(Clone)]
struct Servidor {
    estado: Arc<Estado>,
    enrutador: ToolRouter<Self>,
}

impl Servidor {
    fn nuevo(estado: Arc<Estado>) -> Self {
        Self {
            estado,
            enrutador: Self::tool_router(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct BuscarParametros {
    /// Palabras o frase para buscar en la biblioteca.
    // `texto` era el nombre anterior; la spec dice `consulta`.
    #[serde(alias = "texto")]
    consulta: String,
    /// Nombre o slug del proyecto que se desea limitar.
    proyecto: Option<String>,
    /// Tipo: acta, cambio, ficha, conversacion, doc_proyecto, idea, decision o componente.
    tipo: Option<String>,
    /// Herramienta que registró el documento.
    agente: Option<String>,
    /// Fecha inicial inclusiva, AAAA-MM-DD o RFC 3339 UTC.
    desde: Option<String>,
    /// Fecha final inclusiva, AAAA-MM-DD o RFC 3339 UTC.
    hasta: Option<String>,
    /// Cantidad máxima de resultados (10 por defecto, 50 como máximo).
    #[serde(default = "limite_por_defecto")]
    limite: usize,
}

#[derive(Deserialize, JsonSchema)]
struct DondeQuedamosParametros {
    /// Nombre o slug del proyecto.
    proyecto: String,
}

#[derive(Deserialize, JsonSchema)]
struct LeerParametros {
    /// Id del documento (A-…, C-…, I-…, D-…, COMP:<slug>:<componente>, FICHA:<slug>,
    /// conv:<herramienta>:<sesion> con #m<n> opcional, doc:<ruta>) o la ruta absoluta de un
    /// documento.
    // `id` era el nombre anterior; la spec dice `id_o_ruta`.
    #[serde(alias = "id")]
    id_o_ruta: String,
    /// Nivel de detalle: resumen (por defecto), completo o fuentes.
    #[serde(default = "nivel_por_defecto")]
    nivel: String,
}

#[derive(Deserialize, JsonSchema)]
struct HistorialParametros {
    /// Nombre o slug del proyecto.
    proyecto: String,
    /// Ruta relativa o absoluta del archivo.
    ruta: String,
}

#[derive(Deserialize, JsonSchema)]
struct RegistrarActaParametros {
    /// Slug o nombre del proyecto.
    proyecto: String,
    /// Modelo que atendió la sesión.
    modelo: String,
    /// Carpeta de trabajo, en ruta absoluta y sin `..`, dentro de una ubicación del proyecto.
    carpeta: String,
    /// Qué se hizo.
    que_hice: String,
    /// Por qué se hizo.
    por_que: String,
    /// Verificación realizada.
    verificacion: String,
    /// Pendiente que queda.
    pendiente: String,
    /// Rutas absolutas, o relativas a la raíz del repositorio.
    archivos: Option<Vec<String>>,
    /// Ideas para más adelante.
    ideas: Option<String>,
    /// Id de sesión de conversación.
    sesion: Option<String>,
}

#[tool_router]
impl Servidor {
    #[tool(description = "Lista proyectos y la primera línea de cada ficha.")]
    async fn proyectos(&self) -> CallToolResult {
        let estado = self.estado.clone();
        ejecutar_en_bloqueante(move || herramientas::proyectos(&estado)).await
    }

    #[tool(description = "Muestra la ficha, los componentes con página, los últimos cambios, los pendientes y las ideas a medias del proyecto.")]
    async fn donde_quedamos(
        &self,
        Parameters(parametros): Parameters<DondeQuedamosParametros>,
    ) -> CallToolResult {
        let estado = self.estado.clone();
        ejecutar_en_bloqueante(move || {
            herramientas::donde_quedamos(&estado, &parametros.proyecto)
        })
        .await
    }

    #[tool(description = "Busca actas, cambios, ideas, decisiones, componentes, fichas, conversaciones y documentos.")]
    async fn buscar(
        &self,
        Parameters(parametros): Parameters<BuscarParametros>,
    ) -> CallToolResult {
        let estado = self.estado.clone();
        ejecutar_en_bloqueante(move || {
            // Un `tipo` vacío cuenta como ausente, igual que los demás filtros.
            let tipo = parametros
                .tipo
                .as_deref()
                .map(str::trim)
                .filter(|tipo| !tipo.is_empty())
                .map(parsear_tipo)
                .transpose()?;
            herramientas::buscar(
                &estado,
                Consulta {
                    texto: parametros.consulta,
                    proyecto: parametros.proyecto,
                    tipo,
                    agente: parametros.agente,
                    desde: parametros.desde,
                    hasta: parametros.hasta,
                    limite: parametros.limite,
                },
            )
        })
        .await
    }

    #[tool(description = "Lee un documento como resumen, completo o con sus fuentes.")]
    async fn leer(&self, Parameters(parametros): Parameters<LeerParametros>) -> CallToolResult {
        let estado = self.estado.clone();
        ejecutar_en_bloqueante(move || {
            herramientas::leer(&estado, &parametros.id_o_ruta, &parametros.nivel)
        })
        .await
    }

    #[tool(description = "Consulta el historial de cambios de un archivo del proyecto.")]
    async fn historial_archivo(
        &self,
        Parameters(parametros): Parameters<HistorialParametros>,
    ) -> CallToolResult {
        let estado = self.estado.clone();
        ejecutar_en_bloqueante(move || {
            herramientas::historial_archivo(&estado, &parametros.proyecto, &parametros.ruta)
        })
        .await
    }

    #[tool(description = "Registra un acta filtrada y la deja en la cola del escriba.")]
    async fn registrar_acta(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(parametros): Parameters<RegistrarActaParametros>,
    ) -> CallToolResult {
        let cliente_mcp = agente_de_conexion(&context);
        let estado = self.estado.clone();
        let parametros = ParamsActa {
            proyecto: parametros.proyecto,
            modelo: parametros.modelo,
            carpeta: parametros.carpeta,
            que_hice: parametros.que_hice,
            por_que: parametros.por_que,
            verificacion: parametros.verificacion,
            pendiente: parametros.pendiente,
            archivos: parametros.archivos,
            ideas: parametros.ideas,
            sesion: parametros.sesion,
        };
        ejecutar_en_bloqueante(move || {
            herramientas::registrar_acta(&estado, &cliente_mcp, parametros)
        })
        .await
    }
}

#[tool_handler(router = self.enrutador)]
impl ServerHandler for Servidor {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

/// Crea el servicio MCP HTTP y protege las solicitudes con los validadores locales de rmcp.
pub fn ruta_mcp(estado: Arc<Estado>) -> axum::Router {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_origins([
            "http://localhost:*",
            "http://127.0.0.1:*",
            "http://[::1]:*",
        ])
        .enforce_origin_validation();
    let servicio = StreamableHttpService::new(
        move || Ok(Servidor::nuevo(estado.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    axum::Router::new().nest_service("/mcp", servicio)
}

async fn ejecutar_en_bloqueante(
    tarea: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
) -> CallToolResult {
    match tokio::task::spawn_blocking(tarea).await {
        Ok(Ok(texto)) => CallToolResult::success(vec![ContentBlock::text(texto)]),
        Ok(Err(error)) => resultado_de_error(&format!("La herramienta falló: {error:#}")),
        Err(error) => resultado_de_error(&format!(
            "La tarea de la herramienta se interrumpió: {error}"
        )),
    }
}

fn resultado_de_error(error: &str) -> CallToolResult {
    let error_filtrado = Filtro::nuevo().filtrar(error).texto;
    // Cada error ya dice qué falló y qué hacer: no se le agrega un sufijo fijo.
    CallToolResult::error(vec![ContentBlock::text(sin_puntos_repetidos(
        &error_filtrado,
    ))])
}

/// Un texto que ya termina en punto no debe cerrar en `..`: varios puntos finales quedan en uno.
fn sin_puntos_repetidos(texto: &str) -> String {
    let texto = texto.trim_end();
    let sin_puntos = texto.trim_end_matches('.');
    if texto.len() - sin_puntos.len() > 1 {
        format!("{sin_puntos}.")
    } else {
        texto.to_owned()
    }
}

fn parsear_tipo(tipo: &str) -> anyhow::Result<TipoDoc> {
    match tipo {
        "acta" => Ok(TipoDoc::Acta),
        "cambio" => Ok(TipoDoc::Cambio),
        "ficha" => Ok(TipoDoc::Ficha),
        "conversacion" | "conversación" => Ok(TipoDoc::Conversacion),
        "doc_proyecto" => Ok(TipoDoc::DocProyecto),
        "idea" => Ok(TipoDoc::Idea),
        "decision" | "decisión" => Ok(TipoDoc::Decision),
        "componente" => Ok(TipoDoc::Componente),
        _ => anyhow::bail!(
            "Tipo de documento inválido: usa acta, cambio, ficha, conversacion, doc_proyecto, idea, decision o componente."
        ),
    }
}

fn agente_de_conexion(context: &RequestContext<RoleServer>) -> String {
    if let Some(parts) = context.extensions.get::<axum::http::request::Parts>() {
        if let Some(agente) = parts
            .uri
            .query()
            .and_then(|consulta| parametro_de_consulta(consulta, "agente"))
            .filter(|valor| !valor.trim().is_empty())
        {
            return agente.trim().to_owned();
        }
        if let Some(agente) = parts
            .headers
            .get("x-alejandria-agente")
            .and_then(|valor| valor.to_str().ok())
            .map(str::trim)
            .filter(|valor| !valor.is_empty())
        {
            return agente.to_owned();
        }
    }
    context
        .peer
        .peer_info()
        .map(|informacion| informacion.client_info.name.clone())
        .map(|nombre| nombre.trim().to_owned())
        .filter(|nombre| !nombre.is_empty())
        .unwrap_or_else(|| "desconocido".into())
}

fn parametro_de_consulta(consulta: &str, clave: &str) -> Option<String> {
    for par in consulta.split('&') {
        let (k, v) = par.split_once('=').unwrap_or((par, ""));
        if decodificar_porcentaje(k) == clave {
            return Some(decodificar_porcentaje(v));
        }
    }
    None
}

fn decodificar_porcentaje(texto: &str) -> String {
    let bytes = texto.as_bytes();
    let mut salida = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                salida.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                if let Some(valor) = hex.and_then(|s| u8::from_str_radix(s, 16).ok()) {
                    salida.push(valor);
                    i += 3;
                } else {
                    salida.push(bytes[i]);
                    i += 1;
                }
            }
            otro => {
                salida.push(otro);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&salida).into_owned()
}

fn limite_por_defecto() -> usize {
    10
}

fn nivel_por_defecto() -> String {
    "resumen".into()
}
