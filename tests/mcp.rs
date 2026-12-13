use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use alejandria::biblioteca::Biblioteca;
use alejandria::indice::{DocIndexado, Indice, TipoDoc};
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::servicio::{herramientas::Estado, mcp::ruta_mcp};
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientCapabilities, Implementation};
use rmcp::service::RunningService;
use rmcp::transport::{
    StreamableHttpClientTransport,
    streamable_http_client::StreamableHttpClientTransportConfig,
};
use rmcp::{RoleClient, ServiceExt, model::ClientConfig};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

const PROYECTO: &str = "atlas";

type Cliente = RunningService<RoleClient, ClientConfig>;

/// Un servidor MCP real en `127.0.0.1:0` con una biblioteca de prueba y un proyecto
/// registrado (`atlas`, con su ubicación en `proyecto/` dentro del tempdir).
struct Banco {
    estado: Arc<Estado>,
    direccion: SocketAddr,
    servidor: JoinHandle<std::io::Result<()>>,
    carpeta: String,
    _temporal: TempDir,
}

impl Banco {
    async fn nuevo() -> anyhow::Result<Banco> {
        let temporal = TempDir::new()?;
        let raiz_biblioteca = temporal.path().join("biblioteca");
        let ubicacion = temporal.path().join("proyecto");
        fs::create_dir_all(&ubicacion)?;
        let carpeta = ubicacion.to_string_lossy().replace('\\', "/");
        let carpeta_proyecto = raiz_biblioteca.join(PROYECTO);
        fs::create_dir_all(&carpeta_proyecto)?;
        fs::write(
            carpeta_proyecto.join("proyecto.toml"),
            format!(
                "nombre = \"Atlas\"\nslug = \"{PROYECTO}\"\n\n\
                 [[ubicaciones]]\nruta = \"{carpeta}\"\ntipo = \"git\"\nrama_principal = \"main\"\n"
            ),
        )?;
        let filtro = Arc::new(Filtro::nuevo());
        let estado = Arc::new(Estado {
            biblioteca: Biblioteca::abrir(&raiz_biblioteca, filtro.clone())?,
            indice: Indice::abrir(&temporal.path().join("indice.db"))?,
            filtro,
            exclusiones: Exclusiones::desde(&[], temporal.path())?,
        });
        let router = ruta_mcp(estado.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let direccion = listener.local_addr()?;
        let servidor = tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Banco {
            estado,
            direccion,
            servidor,
            carpeta,
            _temporal: temporal,
        })
    }

    /// Un cliente que se presenta con `nombre` en el saludo (`clientInfo.name`).
    async fn cliente(&self, nombre: &str) -> anyhow::Result<Cliente> {
        let transporte = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", self.direccion)),
        );
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new(nombre, "0.1.0"),
        );
        Ok(config.serve(transporte).await?)
    }

    async fn apagar(self, cliente: Cliente) {
        let _ = cliente.cancel().await;
        self.servidor.abort();
        let _ = self.servidor.await;
    }

    fn indexar(&self, id: &str, tipo: TipoDoc, titulo: &str, cuerpo: &str) {
        self.estado
            .indice
            .indexar(&DocIndexado {
                id: id.into(),
                proyecto: PROYECTO.into(),
                tipo,
                titulo: titulo.into(),
                cuerpo: cuerpo.into(),
                ruta: "docs/prueba.md".into(),
                fecha: "2026-12-05T12:00:00Z".into(),
                agente: Some("codex".into()),
            })
            .unwrap();
    }
}

async fn llamar(cliente: &Cliente, herramienta: &'static str, argumentos: Value) -> CallToolResult {
    let argumentos = argumentos.as_object().expect("los argumentos son un objeto").clone();
    cliente
        .call_tool(CallToolRequestParams::new(herramienta).with_arguments(argumentos))
        .await
        .expect("la llamada no debe fallar en el transporte")
}

fn texto(resultado: &CallToolResult) -> String {
    resultado
        .content
        .iter()
        .filter_map(|bloque| bloque.as_text())
        .map(|bloque| bloque.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn inicializa_y_publica_las_seis_herramientas() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let cliente = banco.cliente("prueba").await?;

    let listado = cliente.list_tools(None).await?;
    for esperado in [
        "proyectos",
        "donde_quedamos",
        "buscar",
        "leer",
        "historial_archivo",
        "registrar_acta",
    ] {
        assert!(
            listado
                .tools
                .iter()
                .any(|herramienta| herramienta.name.as_ref() == esperado),
            "falta la herramienta {esperado}"
        );
    }
    assert_eq!(listado.tools.len(), 6);

    banco.apagar(cliente).await;
    Ok(())
}

/// Ítems 6 y 10: los parámetros llevan los nombres de la spec (`consulta`, `id_o_ruta`) y `nivel`
/// es opcional en el esquema JSON.
#[tokio::test]
async fn el_esquema_usa_los_nombres_de_la_spec_y_nivel_es_opcional() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let cliente = banco.cliente("prueba").await?;

    let listado = cliente.list_tools(None).await?;
    let esquema = |nombre: &str| {
        listado
            .tools
            .iter()
            .find(|herramienta| herramienta.name.as_ref() == nombre)
            .unwrap_or_else(|| panic!("falta {nombre}"))
            .input_schema
            .clone()
    };
    let obligatorios = |esquema: &serde_json::Map<String, Value>| -> Vec<String> {
        esquema
            .get("required")
            .and_then(Value::as_array)
            .map(|lista| lista.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };

    let leer = esquema("leer");
    assert!(leer["properties"].get("id_o_ruta").is_some(), "{leer:?}");
    assert!(leer["properties"].get("nivel").is_some(), "{leer:?}");
    assert_eq!(obligatorios(&leer), ["id_o_ruta"], "{leer:?}");
    assert_eq!(leer["properties"]["nivel"]["default"], "resumen", "{leer:?}");
    let buscar = esquema("buscar");
    assert!(buscar["properties"].get("consulta").is_some(), "{buscar:?}");
    assert_eq!(obligatorios(&buscar), ["consulta"], "{buscar:?}");

    banco.apagar(cliente).await;
    Ok(())
}

/// Ítem 3: la herramienta se llama por el cliente MCP; la herramienta del acta sale de
/// `clientInfo.name` del saludo y el nombre original queda en `cliente_mcp`.
#[tokio::test]
async fn registrar_acta_guarda_el_cliente_mcp_y_la_herramienta() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let cliente = banco.cliente("codex-mcp-client").await?;

    let resultado = llamar(
        &cliente,
        "registrar_acta",
        json!({
            "proyecto": PROYECTO,
            "modelo": "gpt-prueba",
            "carpeta": banco.carpeta,
            "que_hice": "Se probó el registro por MCP",
            "por_que": "Comprobar la identidad del cliente",
            "verificacion": "cargo test",
            "pendiente": "Nada",
        }),
    )
    .await;

    assert_ne!(resultado.is_error, Some(true), "{}", texto(&resultado));
    assert!(texto(&resultado).contains("guardada"), "{}", texto(&resultado));
    let actas = banco.estado.biblioteca.listar_actas(PROYECTO)?;
    assert_eq!(actas.len(), 1);
    assert_eq!(actas[0].agente.herramienta, "codex");
    assert_eq!(actas[0].cliente_mcp, "codex-mcp-client");
    assert_eq!(actas[0].agente.modelo.as_deref(), Some("gpt-prueba"));

    banco.apagar(cliente).await;
    Ok(())
}

/// Ítems 3 y 14: un error de una herramienta es un resultado de herramienta (`is_error`) con texto
/// en español, no un error de transporte; y el texto no termina en `..`.
#[tokio::test]
async fn un_error_de_herramienta_es_un_resultado_con_texto_en_espanol() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let cliente = banco.cliente("prueba").await?;

    let resultado = llamar(&cliente, "donde_quedamos", json!({"proyecto": "no-existe"})).await;

    assert_eq!(resultado.is_error, Some(true));
    let mensaje = texto(&resultado);
    assert!(mensaje.contains("No encontré el proyecto no-existe"), "{mensaje}");
    assert!(mensaje.contains("proyectos"), "dice qué hacer: {mensaje}");
    assert!(!mensaje.contains("Revisa los parámetros"), "{mensaje}");
    assert!(!mensaje.ends_with(".."), "{mensaje}");

    banco.apagar(cliente).await;
    Ok(())
}

/// Ítems 6, 10 y 11: `leer` sin `nivel` devuelve el resumen; `buscar` trata `tipo: ""` como
/// ausente; y los nombres anteriores (`id`, `texto`) siguen valiendo como alias.
#[tokio::test]
async fn leer_sin_nivel_y_buscar_con_filtros_vacios() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let cliente = banco.cliente("prueba").await?;
    let cuerpo = format!("Cuerpo con la palabra faro. {}", "relleno ".repeat(300));
    banco.indexar("A-20261205-120000-0001", TipoDoc::Acta, "Acta de prueba", &cuerpo);

    // Sin `nivel`: el resumen (campos clave más 800 caracteres, recortado).
    let resultado = llamar(&cliente, "leer", json!({"id_o_ruta": "A-20261205-120000-0001"})).await;
    assert_ne!(resultado.is_error, Some(true), "{}", texto(&resultado));
    let resumen = texto(&resultado);
    assert!(resumen.starts_with("A-20261205-120000-0001 · acta · atlas"), "{resumen}");
    assert!(resumen.contains("Cuerpo con la palabra faro."));
    assert!(resumen.ends_with("[recortado]"), "el resumen se recorta: {resumen}");
    assert!(resumen.chars().count() < 1000);

    // El nombre anterior, `id`, sigue valiendo.
    let antiguo = llamar(&cliente, "leer", json!({"id": "A-20261205-120000-0001", "nivel": "resumen"})).await;
    assert_eq!(texto(&antiguo), resumen);

    // `tipo`, `proyecto` y `agente` vacíos cuentan como ausentes.
    let busqueda = llamar(
        &cliente,
        "buscar",
        json!({"consulta": "faro", "tipo": "", "proyecto": "", "agente": "", "desde": "", "hasta": ""}),
    )
    .await;
    assert_ne!(busqueda.is_error, Some(true), "{}", texto(&busqueda));
    assert!(texto(&busqueda).contains("A-20261205-120000-0001"), "{}", texto(&busqueda));

    // El nombre anterior, `texto`, sigue valiendo.
    let antigua = llamar(&cliente, "buscar", json!({"texto": "faro"})).await;
    assert!(texto(&antigua).contains("A-20261205-120000-0001"), "{}", texto(&antigua));

    // Un tipo desconocido sí es un error de herramienta.
    let invalido = llamar(&cliente, "buscar", json!({"consulta": "faro", "tipo": "otra-cosa"})).await;
    assert_eq!(invalido.is_error, Some(true));

    banco.apagar(cliente).await;
    Ok(())
}

/// `buscar` acepta `idea`, `decision` y `componente` como tipo, y `leer` abre sus ids.
#[tokio::test]
async fn buscar_y_leer_aceptan_ideas_decisiones_y_componentes() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let cliente = banco.cliente("prueba").await?;
    banco.indexar("I-0000abcd", TipoDoc::Idea, "Idea del faro", "Estado: a medias\n\nEl faro guía.");
    banco.indexar("D-0000abcd", TipoDoc::Decision, "Decisión del faro", "Estado: vigente\n\nEl faro manda.");
    banco.indexar("COMP:atlas:faro", TipoDoc::Componente, "faro", "El faro es un componente.");

    for (tipo, id) in [
        ("idea", "I-0000abcd"),
        ("decision", "D-0000abcd"),
        ("decisión", "D-0000abcd"),
        ("componente", "COMP:atlas:faro"),
    ] {
        let busqueda = llamar(&cliente, "buscar", json!({"consulta": "faro", "tipo": tipo})).await;
        assert_ne!(busqueda.is_error, Some(true), "{tipo}: {}", texto(&busqueda));
        let lineas = texto(&busqueda);
        assert_eq!(lineas.lines().count(), 1, "{tipo}: {lineas}");
        assert!(lineas.starts_with(id), "{tipo}: {lineas}");
        let lectura = llamar(&cliente, "leer", json!({"id_o_ruta": id, "nivel": "completo"})).await;
        assert_ne!(lectura.is_error, Some(true), "{id}: {}", texto(&lectura));
        assert!(texto(&lectura).contains("faro"), "{id}: {}", texto(&lectura));
    }

    banco.apagar(cliente).await;
    Ok(())
}

/// Un `POST /mcp` escrito a mano. Devuelve la línea de estado: el cuerpo no importa y una
/// respuesta de streaming no termina, así que no se espera al final.
async fn estado_http(
    direccion: SocketAddr,
    host: &str,
    origen: Option<&str>,
) -> anyhow::Result<String> {
    let cuerpo = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "crudo", "version": "0.1.0"}
        }
    })
    .to_string();
    let mut solicitud = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n",
        cuerpo.len()
    );
    if let Some(origen) = origen {
        solicitud.push_str(&format!("Origin: {origen}\r\n"));
    }
    solicitud.push_str("\r\n");
    solicitud.push_str(&cuerpo);

    let mut flujo = TcpStream::connect(direccion).await?;
    flujo.write_all(solicitud.as_bytes()).await?;
    let mut lector = BufReader::new(flujo);
    let mut linea = String::new();
    tokio::time::timeout(Duration::from_secs(10), lector.read_line(&mut linea)).await??;
    Ok(linea.trim().to_owned())
}

/// Ítem 3: contra DNS rebinding, un `Host` o un `Origin` ajenos dan 403; los locales, 200.
#[tokio::test]
async fn host_y_origin_ajenos_dan_403() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;
    let direccion = banco.direccion;

    let host_ajeno = estado_http(direccion, "evil.example", None).await?;
    assert!(host_ajeno.starts_with("HTTP/1.1 403"), "{host_ajeno}");
    let origen_ajeno =
        estado_http(direccion, &direccion.to_string(), Some("http://evil.example")).await?;
    assert!(origen_ajeno.starts_with("HTTP/1.1 403"), "{origen_ajeno}");

    // Controles: la misma solicitud con un `Host` y un `Origin` locales sí pasa. Sin ellos, un 403
    // por otra causa (una solicitud mal armada) daría por buena la prueba.
    let local = estado_http(direccion, &direccion.to_string(), None).await?;
    assert!(local.starts_with("HTTP/1.1 200"), "{local}");
    let origen_local = estado_http(
        direccion,
        &direccion.to_string(),
        Some("http://localhost:3000"),
    )
    .await?;
    assert!(origen_local.starts_with("HTTP/1.1 200"), "{origen_local}");

    banco.servidor.abort();
    let _ = banco.servidor.await;
    Ok(())
}

#[tokio::test]
async fn identificador_explicito_por_conexion_en_url_y_cabecera() -> anyhow::Result<()> {
    let banco = Banco::nuevo().await?;

    // 1. Query parameter ?agente=antigravity sobrescribe un clientInfo genérico ("rmcp").
    let transporte_query = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!(
            "http://{}/mcp?agente=antigravity",
            banco.direccion
        )),
    );
    let cliente_query = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("rmcp", "0.1.0"),
    )
    .serve(transporte_query)
    .await?;
    let r1 = llamar(
        &cliente_query,
        "registrar_acta",
        json!({
            "proyecto": PROYECTO,
            "modelo": "gemini-4",
            "carpeta": banco.carpeta,
            "que_hice": "Acta con query param",
            "por_que": "Probar agente por conexión",
            "verificacion": "cargo test",
            "pendiente": "Nada",
        }),
    )
    .await;
    assert_ne!(r1.is_error, Some(true), "{}", texto(&r1));

    // 2. Cabecera X-Alejandria-Agente: claude_code sobrescribe clientInfo genérico ("rmcp").
    let mut headers = std::collections::HashMap::new();
    headers.insert(
        axum::http::HeaderName::from_static("x-alejandria-agente"),
        axum::http::HeaderValue::from_static("claude_code"),
    );
    let transporte_hdr = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", banco.direccion))
            .custom_headers(headers),
    );
    let cliente_hdr = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("rmcp", "0.1.0"),
    )
    .serve(transporte_hdr)
    .await?;
    let r2 = llamar(
        &cliente_hdr,
        "registrar_acta",
        json!({
            "proyecto": PROYECTO,
            "modelo": "haiku",
            "carpeta": banco.carpeta,
            "que_hice": "Acta con cabecera",
            "por_que": "Probar cabecera de agente",
            "verificacion": "cargo test",
            "pendiente": "Nada",
        }),
    )
    .await;
    assert_ne!(r2.is_error, Some(true), "{}", texto(&r2));

    let actas = banco.estado.biblioteca.listar_actas(PROYECTO)?;
    assert_eq!(actas.len(), 2);
    let por_titulo: std::collections::HashMap<_, _> = actas
        .iter()
        .map(|a| (a.que_hice.as_str(), a.agente.herramienta.as_str()))
        .collect();
    assert_eq!(por_titulo["Acta con query param"], "antigravity");
    assert_eq!(por_titulo["Acta con cabecera"], "claude_code");

    let _ = cliente_query.cancel().await;
    banco.apagar(cliente_hdr).await;
    Ok(())
}
