use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use alejandria::app::{self, App};
use alejandria::config::{
    Config, ConfigExclusiones, ConfigFuentes, ConfigRutas, ConfigServidor, ConfigVigilante,
};
use alejandria::conversaciones::{Conversacion, Lector, Mensaje, Rol};
use alejandria::escriba::proveedor::{Proveedor, ProveedorFijo};
use alejandria::indice::{Consulta, Indice, TipoDoc, TipoTrabajo, Uso};
use alejandria::modelo::{FuenteArchivo, id_cambio_de_acta};
use alejandria::servicio::herramientas::{self, ParamsActa};
use anyhow::Result;
use axum::body::Body;
use axum::http::{Method, Request};
use chrono::{NaiveDate, TimeZone, Utc};
use regex::RegexSet;
use rusqlite::Connection;
use tempfile::TempDir;
use tower::ServiceExt;

const RESPUESTA_ESCRIBA: &str =
    r#"{"titulo":"Cambio aislado","cuerpo":"Cambio documentado (deducción).","componentes":[]}"#;

/// Un puerto libre elegido al momento (el sistema asigna uno al escuchar en el 0): las pruebas
/// nunca usan el puerto del servidor real, que puede estar encendido todo el tiempo.
fn puerto_libre() -> u16 {
    let oyente = TcpListener::bind("127.0.0.1:0").unwrap();
    oyente.local_addr().unwrap().port()
}

/// Un puerto distinto del dado, para los casos de «otro puerto»: usar uno fijo podría coincidir
/// con el puerto libre elegido justo en esa prueba.
fn puerto_distinto(puerto: u16) -> u16 {
    puerto.wrapping_add(1).max(1)
}

fn config(raiz: &Path) -> Config {
    Config {
        idioma: alejandria::config::Idioma::Es,
        servidor: ConfigServidor {
            direccion: "127.0.0.1:0".into(),
            token_env: None,
        },
        rutas: ConfigRutas { datos: "datos".into() },
        vigilante: ConfigVigilante {
            intervalo_conversaciones_seg: 60,
            intervalo_documentos_min: 360,
            dias_codex: 3,
        },
        fuentes: ConfigFuentes {
            claude_code: raiz.join("fuentes/claude").to_string_lossy().into_owned(),
            codex: raiz.join("fuentes/codex").to_string_lossy().into_owned(),
            opencode: None,
            antigravity: None,
        },
        exclusiones: ConfigExclusiones {
            patrones: Vec::new(),
            patrones_pruebas: vec!["cargo test".into()],
        },
        escriba: None,
    }
}

fn escribir_proyecto(raiz: &Path, ubicacion: &Path) {
    let carpeta = raiz.join("datos/biblioteca/atlas");
    fs::create_dir_all(&carpeta).unwrap();
    let ubicacion = ubicacion.to_string_lossy().replace('\\', "/");
    fs::write(
        carpeta.join("proyecto.toml"),
        format!(
            "nombre = \"Atlas\"\nslug = \"atlas\"\nexclusiones = [\"privado/**\"]\n\n[[ubicaciones]]\nruta = \"{ubicacion}\"\ntipo = \"carpeta\"\n"
        ),
    )
    .unwrap();
}

fn conversacion(cwd: &Path, sesion: &str, texto: &str) -> Conversacion {
    let fecha = Utc.with_ymd_and_hms(2026, 12, 5, 12, 0, 0).unwrap();
    Conversacion {
        herramienta: "codex".into(),
        sesion: sesion.into(),
        cwd: cwd.to_string_lossy().replace('\\', "/"),
        rama: Some("main".into()),
        modelo: Some("modelo-prueba".into()),
        inicio: fecha,
        fin: fecha,
        mensajes: vec![Mensaje {
            n: 1,
            rol: Rol::Asistente,
            fecha,
            texto: texto.into(),
        }],
        ediciones: Vec::new(),
        pruebas: Vec::new(),
        tokens: None,
        reconocidos: Default::default(),
        no_reconocidos: Default::default(),
    }
}

struct LectorFijo {
    herramienta: &'static str,
    archivo: PathBuf,
    conversacion: Conversacion,
}

impl Lector for LectorFijo {
    fn herramienta(&self) -> &'static str {
        self.herramienta
    }

    fn candidatos(&self, _ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        Ok(vec![self.archivo.clone()])
    }

    fn leer(&self, _archivo: &Path, _pruebas: &RegexSet) -> Result<Option<Conversacion>> {
        Ok(Some(self.conversacion.clone()))
    }
}

fn instalar_lector(app: &mut App, raiz: &Path, texto: &str, sesion: &str) -> PathBuf {
    let archivo = raiz.join(format!("fuente-{sesion}.jsonl"));
    fs::write(&archivo, "fixture de conversación\n").unwrap();
    let ubicacion = raiz.join("proyecto");
    let vigilante = Arc::get_mut(&mut app.vigilante).expect("el vigilante debe ser exclusivo");
    vigilante.lectores = vec![Box::new(LectorFijo {
        herramienta: "codex",
        archivo: archivo.clone(),
        conversacion: conversacion(&ubicacion, sesion, texto),
    })];
    archivo
}

fn respuesta_fija() -> Arc<ProveedorFijo> {
    Arc::new(ProveedorFijo::nuevo(vec![Ok(RESPUESTA_ESCRIBA.into())]))
}

fn app_temporal(raiz: &Path, proveedor: Arc<dyn Proveedor>) -> App {
    let config = config(raiz);
    app::armar(&config, raiz, &raiz.join("hogar-falso"), proveedor).unwrap()
}

#[test]
fn canario_total() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    let ubicacion = raiz.join("proyecto");
    fs::create_dir_all(ubicacion.join("privado")).unwrap();
    fs::create_dir_all(ubicacion.join("docs")).unwrap();
    fs::write(ubicacion.join("docs/visible.md"), "Documentación visible.").unwrap();
    let canario_exclusion = "EXCLUSION_CANARIO_SOLO_EN_EL_ARCHIVO";
    fs::write(
        ubicacion.join("privado/secreto.md"),
        format!("Contenido excluido: {canario_exclusion}"),
    )
    .unwrap();
    escribir_proyecto(raiz, &ubicacion);

    let proveedor = respuesta_fija();
    let proveedor_dinamico: Arc<dyn Proveedor> = proveedor.clone();
    let mut app = app_temporal(raiz, proveedor_dinamico);
    instalar_lector(
        &mut app,
        raiz,
        "Diseño observado. Authorization: Bearer canarioTOKEN1234567890",
        "canario-conversacion",
    );

    assert_eq!(app.vigilante.pasada_documentos().unwrap(), 1);
    assert_eq!(app.vigilante.pasada_conversaciones().unwrap(), 1);
    let respuesta = herramientas::registrar_acta(
        &app.estado,
        "codex-cli",
        ParamsActa {
            proyecto: "atlas".into(),
            modelo: "modelo-prueba".into(),
            carpeta: ubicacion.to_string_lossy().replace('\\', "/"),
            que_hice: "Trabajo completado.".into(),
            por_que: "password=CANARIO_DE_ACTA_4321".into(),
            verificacion: "Prueba local.".into(),
            pendiente: String::new(),
            archivos: None,
            ideas: None,
            sesion: Some("canario-conversacion".into()),
        },
    )
    .unwrap();
    assert!(respuesta.contains("Pendiente de procesar"));
    let ahora = Utc::now();
    for espera in 0..=5 {
        assert!(app
            .escriba
            .procesar_siguiente(ahora + chrono::Duration::minutes(i64::from(espera) * 2))
            .unwrap());
        if espera < 5 {
            assert!(proveedor.recibido().is_empty(), "la copia previa debe esperar a que madure");
        }
    }

    let biblioteca = app.estado.biblioteca.raiz();
    let git = Command::new("git")
        .args(["-C", biblioteca.to_str().unwrap(), "log", "-p", "--all"])
        .output()
        .unwrap();
    assert!(git.status.success());
    let conexion = Connection::open(raiz.join("datos/indice.db")).unwrap();
    let trabajos: String = conexion
        .query_row(
            "SELECT COALESCE(group_concat(CAST(id AS TEXT) || '|' || tipo || '|' || proyecto || '|' || objetivo || '|' || estado || '|' || COALESCE(error, '')), '') FROM trabajos",
            [],
            |fila| fila.get(0),
        )
        .unwrap();
    let fts: String = conexion
        .query_row(
            "SELECT COALESCE(group_concat(id || '|' || titulo || '|' || cuerpo), '') FROM documentos_fts",
            [],
            |fila| fila.get(0),
        )
        .unwrap();
    let recibidos = proveedor.recibido();
    assert!(!recibidos.is_empty());
    let recibidos = recibidos.join("\n");
    assert!(recibidos.contains("Diseño observado"));
    assert!(recibidos.contains("[secreto eliminado:"));
    let archivos_datos = texto_de_archivos(&raiz.join("datos"));
    let evidencia = format!(
        "{archivos_datos}\n{}\n{trabajos}\n{fts}\n{recibidos}",
        String::from_utf8_lossy(&git.stdout)
    );
    for canario in [
        canario_exclusion,
        "CANARIO_DE_ACTA_4321",
        "canarioTOKEN1234567890",
    ] {
        assert!(
            !evidencia.contains(canario),
            "el canario {canario} apareció en datos, git, SQLite o el escriba"
        );
    }
}

#[test]
fn indice_reconstruido() {
    comprobar_indice_reconstruido(true);
}

#[test]
fn indice_reconstruido_sin_borrar_la_base() {
    comprobar_indice_reconstruido(false);
}

fn comprobar_indice_reconstruido(borrar_base: bool) {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    let ubicacion = raiz.join("proyecto");
    fs::create_dir_all(&ubicacion).unwrap();
    escribir_proyecto(raiz, &ubicacion);
    fs::write(
        ubicacion.join("guia.md"),
        "Instrucciones para la puesta en marcha.",
    )
    .unwrap();
    let config = config(raiz);
    let proveedor: Arc<dyn Proveedor> = respuesta_fija();
    let mut app = app::armar(&config, raiz, &raiz.join("hogar-falso"), proveedor.clone()).unwrap();
    instalar_lector(
        &mut app,
        raiz,
        "La idea pendiente es usar launcher cloudflare para el despliegue.",
        "reindexar",
    );
    assert_eq!(app.vigilante.pasada_conversaciones().unwrap(), 1);
    assert_eq!(app.vigilante.pasada_documentos().unwrap(), 1);
    herramientas::registrar_acta(
        &app.estado,
        "codex-cli",
        ParamsActa {
            proyecto: "atlas".into(),
            modelo: "modelo-prueba".into(),
            carpeta: ubicacion.to_string_lossy().replace('\\', "/"),
            que_hice: "Actualicé la guía.".into(),
            por_que: "Documentar la puesta en marcha.".into(),
            verificacion: String::new(),
            pendiente: String::new(),
            archivos: Some(vec!["guia.md".into()]),
            ideas: None,
            sesion: None,
        },
    )
    .unwrap();
    assert!(app.escriba.procesar_siguiente(Utc::now()).unwrap());
    let actas = app.estado.biblioteca.listar_actas("atlas").unwrap();
    let acta = &actas[0].id;
    let cambio = id_cambio_de_acta(acta);
    app.estado
        .biblioteca
        .guardar_ficha("atlas", "Ficha para la puesta en marcha", "prueba")
        .unwrap();
    drop(app);

    let ruta_indice = raiz.join("datos/indice.db");
    if borrar_base {
        fs::remove_file(&ruta_indice).unwrap();
    } else {
        assert!(ruta_indice.is_file());
    }

    let app = app::armar(&config, raiz, &raiz.join("hogar-falso"), proveedor).unwrap();
    assert_eq!(app::reindexar(&app).unwrap(), 5);
    let indice = &app.estado.indice;
    for (id, tipo, fragmento) in [
        (acta.as_str(), TipoDoc::Acta, "Actualicé la guía."),
        (&cambio, TipoDoc::Cambio, "Cambio documentado"),
        (
            "FICHA:atlas",
            TipoDoc::Ficha,
            "Ficha para la puesta en marcha",
        ),
    ] {
        let documento = indice.obtener(id).unwrap().unwrap();
        assert_eq!(documento.tipo, tipo);
        assert!(documento.cuerpo.contains(fragmento));
    }
    let historial = indice.historial_archivo("atlas", "guia.md").unwrap();
    assert_eq!(historial.len(), 1);
    assert_eq!(historial[0].cambio_id, cambio);
    assert_eq!(historial[0].fuente, FuenteArchivo::Declarado);
    let resultados = indice
        .buscar(&Consulta {
            texto: "puesta en marcha".into(),
            proyecto: Some("atlas".into()),
            tipo: Some(TipoDoc::DocProyecto),
            agente: None,
            desde: None,
            hasta: None,
            limite: 10,
        })
        .unwrap();
    assert_eq!(resultados.len(), 1);
    assert!(resultados[0].id.ends_with("/guia.md"));

    let id = "conv:codex:reindexar";
    let resultados = indice
        .buscar(&Consulta {
            texto: "launcher cloudflare".into(),
            proyecto: Some("atlas".into()),
            tipo: None,
            agente: None,
            desde: None,
            hasta: None,
            limite: 10,
        })
        .unwrap();
    assert!(resultados.iter().any(|resultado| resultado.id == id));
    let lectura = herramientas::leer(&app.estado, id, "completo").unwrap();
    assert!(lectura.contains("launcher cloudflare"));
}

#[test]
fn reindexar_usa_las_herramientas_de_los_lectores() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    let ubicacion = raiz.join("proyecto");
    fs::create_dir_all(&ubicacion).unwrap();
    escribir_proyecto(raiz, &ubicacion);
    let mut app = app_temporal(raiz, Arc::new(ProveedorFijo::nuevo(Vec::new())));
    let archivo = raiz.join("fuente.jsonl");
    fs::write(&archivo, "fixture de conversación\n").unwrap();
    let mut conversacion = conversacion(&ubicacion, "reindexar", "Nota para reconstruir.");
    conversacion.herramienta = "lector_local".into();
    Arc::get_mut(&mut app.vigilante).unwrap().lectores = vec![Box::new(LectorFijo {
        herramienta: "lector_local",
        archivo,
        conversacion,
    })];
    assert_eq!(app.vigilante.pasada_conversaciones().unwrap(), 1);
    assert_eq!(app::reindexar(&app).unwrap(), 1);
    assert!(
        app.estado
            .indice
            .obtener("conv:lector_local:reindexar")
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn token_obligatorio() {
    let temporal = TempDir::new().unwrap();
    let proveedor: Arc<dyn Proveedor> = Arc::new(ProveedorFijo::nuevo(Vec::new()));
    let app = app_temporal(temporal.path(), proveedor);
    let puerto = puerto_libre();

    let con_token = app::router(app.estado.clone(), Some("t".into()), puerto);
    assert_eq!(estado_http(con_token.clone(), puerto, "/", None, None).await, 401);
    assert_eq!(
        estado_http(con_token, puerto, "/", None, Some("Bearer t")).await,
        200
    );
    assert_eq!(
        estado_http(app::router(app.estado.clone(), None, puerto), puerto, "/", None, None).await,
        200
    );
}

#[tokio::test]
async fn host_ajeno_da_403() {
    let temporal = TempDir::new().unwrap();
    let proveedor: Arc<dyn Proveedor> = Arc::new(ProveedorFijo::nuevo(Vec::new()));
    let app = app_temporal(temporal.path(), proveedor);
    let puerto = puerto_libre();
    let router = app::router(app.estado, None, puerto);
    for ruta in ["/", "/mcp"] {
        assert_eq!(
            estado_host(router.clone(), ruta, &format!("atacante.example:{puerto}")).await,
            403
        );
    }
}

#[tokio::test]
async fn origen_ajeno_da_403() {
    let temporal = TempDir::new().unwrap();
    let proveedor: Arc<dyn Proveedor> = Arc::new(ProveedorFijo::nuevo(Vec::new()));
    let app = app_temporal(temporal.path(), proveedor);
    let puerto = puerto_libre();
    let router = app::router(app.estado, None, puerto);
    let origen_ajeno = format!("https://atacante.example:{puerto}");
    for ruta in ["/", "/mcp"] {
        assert_eq!(
            estado_http(router.clone(), puerto, ruta, Some(&origen_ajeno), None).await,
            403
        );
    }
}

#[tokio::test]
async fn sin_origen_se_acepta() {
    let temporal = TempDir::new().unwrap();
    let proveedor: Arc<dyn Proveedor> = Arc::new(ProveedorFijo::nuevo(Vec::new()));
    let app = app_temporal(temporal.path(), proveedor);
    let puerto = puerto_libre();
    let router = app::router(app.estado, None, puerto);
    assert_eq!(estado_http(router.clone(), puerto, "/", None, None).await, 200);
    assert_eq!(estado_http(router, puerto, "/mcp", None, None).await, 200);
}

#[tokio::test]
async fn origen_local_en_otro_puerto_da_403() {
    let temporal = TempDir::new().unwrap();
    let app = app_temporal(temporal.path(), Arc::new(ProveedorFijo::nuevo(Vec::new())));
    let puerto = puerto_libre();
    let router = app::router(app.estado, None, puerto);
    let origen_otro_puerto = format!("http://localhost:{}", puerto_distinto(puerto));
    for ruta in ["/mcp", "/"] {
        assert_eq!(
            estado_http(router.clone(), puerto, ruta, Some(&origen_otro_puerto), None).await,
            403,
            "{ruta}"
        );
    }
}

#[tokio::test]
async fn host_local_en_otro_puerto_da_403() {
    let temporal = TempDir::new().unwrap();
    let app = app_temporal(temporal.path(), Arc::new(ProveedorFijo::nuevo(Vec::new())));
    let puerto = puerto_libre();
    let router = app::router(app.estado, None, puerto);
    let host_otro_puerto = format!("127.0.0.1:{}", puerto_distinto(puerto));
    for ruta in ["/", "/mcp"] {
        assert_eq!(
            estado_host(router.clone(), ruta, &host_otro_puerto).await,
            403,
            "{ruta}"
        );
    }
}

#[tokio::test]
async fn host_y_origen_en_el_puerto_servido_se_aceptan() {
    let temporal = TempDir::new().unwrap();
    let app = app_temporal(temporal.path(), Arc::new(ProveedorFijo::nuevo(Vec::new())));
    let puerto = puerto_libre();
    let router = app::router(app.estado, None, puerto);
    let host_local = format!("localhost:{puerto}");
    let origen_local = format!("http://localhost:{puerto}");
    for ruta in ["/", "/mcp"] {
        assert_eq!(
            solicitar_http(
                router.clone(),
                ruta,
                &host_local,
                Some(&origen_local),
                None,
            )
            .await,
            200,
            "{ruta}"
        );
    }
}

#[test]
fn escriba_recarga_proyectos_sin_reiniciar() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    let ubicacion = raiz.join("proyecto");
    fs::create_dir_all(&ubicacion).unwrap();
    let proveedor = respuesta_fija();
    let proveedor_dinamico: Arc<dyn Proveedor> = proveedor.clone();
    let mut app = app_temporal(raiz, proveedor_dinamico);
    escribir_proyecto(raiz, &ubicacion);
    instalar_lector(&mut app, raiz, "Nota de la conversación.", "proyecto-dinamico");
    app.vigilante.pasada_conversaciones().unwrap();
    let resultado = herramientas::registrar_acta(
        &app.estado,
        "codex-cli",
        ParamsActa {
            proyecto: "atlas".into(),
            modelo: "modelo-prueba".into(),
            carpeta: ubicacion.to_string_lossy().replace('\\', "/"),
            que_hice: "Trabajo nuevo.".into(),
            por_que: "Proyecto añadido con el servidor activo.".into(),
            verificacion: String::new(),
            pendiente: String::new(),
            archivos: None,
            ideas: None,
            sesion: Some("proyecto-dinamico".into()),
        },
    );
    assert!(resultado.is_ok());
    let ahora = Utc::now();
    for espera in 0..=5 {
        assert!(app
            .escriba
            .procesar_siguiente(ahora + chrono::Duration::minutes(i64::from(espera) * 2))
            .unwrap());
        if espera < 5 {
            assert!(proveedor.recibido().is_empty(), "la copia previa debe esperar a que madure");
        }
    }
    assert_eq!(proveedor.recibido().len(), 1);
}

#[test]
fn estado_sin_escriba_anuncia_pendientes_sin_recuperarlos() {
    let temporal = TempDir::new().unwrap();
    escribir_config(temporal.path(), "127.0.0.1:0");
    fs::create_dir_all(temporal.path().join("datos")).unwrap();
    let indice = Indice::abrir(&temporal.path().join("datos/indice.db")).unwrap();
    let id = indice.encolar(TipoTrabajo::Ficha, "atlas", "atlas").unwrap();
    let _trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice
        .encolar(TipoTrabajo::Ficha, "atlas", "otra-ficha")
        .unwrap();
    drop(indice);

    let salida = ejecutar_cli(temporal.path(), "estado");
    assert!(salida.status.success(), "{}", salida_texto(&salida));
    let texto = salida_texto(&salida);
    assert!(
        texto.lines().any(|linea| linea == "Trabajos pendientes: 1"),
        "{texto}"
    );
    assert!(texto.contains("El escriba no está configurado"));
    assert_eq!(estado_trabajo(&temporal.path().join("datos/indice.db"), id).0, "en_curso");
}

#[test]
fn estado_muestra_el_costo_en_una_linea_legible() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_config(raiz, "127.0.0.1:0");
    fs::create_dir_all(raiz.join("datos")).unwrap();
    let indice = Indice::abrir(&raiz.join("datos/indice.db")).unwrap();
    for (costo, esperado) in [
        (None, "Costo de hoy: sin datos"),
        (Some(0.12), "Costo de hoy: 0.1200 USD"),
    ] {
        let id = indice
            .encolar(TipoTrabajo::Ficha, "atlas", "atlas")
            .unwrap();
        indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
        indice
            .terminar_trabajo(
                id,
                &Uso {
                    tokens_entrada: 1,
                    tokens_salida: 2,
                    costo_usd: costo,
                },
            )
            .unwrap();
        let salida = ejecutar_cli(raiz, "estado");
        let texto = salida_texto(&salida);
        assert!(salida.status.success(), "{texto}");
        assert!(texto.lines().any(|linea| linea == esperado), "{texto}");
    }
}

#[test]
fn ficha_sale_con_codigo_uno_si_el_tope_ya_se_alcanzo() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_config(raiz, "127.0.0.1:0");
    let ruta = raiz.join("alejandria.toml");
    let config = fs::read_to_string(&ruta).unwrap();
    fs::write(ruta, format!("{config}\n[escriba]\nprograma = \"proveedor-inexistente\"\nargumentos = []\nformato = \"texto\"\ncarpeta_trabajo = \"datos/escriba/trabajo\"\ntope_tokens_diario = 0\n")).unwrap();

    let salida = Command::new(env!("CARGO_BIN_EXE_alejandria"))
        .current_dir(raiz)
        .args(["ficha", "atlas"])
        .env("RUST_LOG", "info")
        .output()
        .unwrap();

    let texto = salida_texto(&salida);
    assert_eq!(salida.status.code(), Some(1), "{texto}");
    assert!(texto.contains("tope diario"), "{texto}");
    assert!(!raiz.join("datos/escriba/trabajo").exists());
}

#[test]
fn reintentar_sin_id_ni_todos_sale_con_uno_y_preserva_la_cola() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_config(raiz, "127.0.0.1:0");
    fs::create_dir_all(raiz.join("datos")).unwrap();
    let ruta_indice = raiz.join("datos/indice.db");
    let indice = Indice::abrir(&ruta_indice).unwrap();
    let id = indice.encolar(TipoTrabajo::ProcesarActa, "atlas", "A-1").unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(id, "fallo de prueba", None).unwrap();
    drop(indice);

    let salida = ejecutar_cli(raiz, "reintentar");
    let texto = salida_texto(&salida);
    assert_eq!(salida.status.code(), Some(1), "{texto}");
    assert!(texto.lines().any(|linea| linea == "Indica el id de un acta o usa --todos."), "{texto}");
    assert_eq!(estado_trabajo(&ruta_indice, id), ("error".into(), 1));
}

#[test]
fn servir_recupera_trabajos_en_curso_una_vez() {
    let temporal = TempDir::new().unwrap();
    escribir_config(temporal.path(), "127.0.0.1:0");
    fs::create_dir_all(temporal.path().join("datos")).unwrap();
    let indice = Indice::abrir(&temporal.path().join("datos/indice.db")).unwrap();
    let id = indice.encolar(TipoTrabajo::Ficha, "atlas", "atlas").unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    drop(indice);

    let mut proceso = Command::new(env!("CARGO_BIN_EXE_alejandria"))
        .current_dir(temporal.path())
        .arg("servir")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let limite = Instant::now() + Duration::from_secs(8);
    let mut resultado = estado_trabajo(&temporal.path().join("datos/indice.db"), id);
    while resultado.0 != "pendiente" && Instant::now() < limite {
        if let Some(estado) = proceso.try_wait().unwrap() {
            panic!("el servidor terminó antes de recuperar el trabajo: {estado}");
        }
        thread::sleep(Duration::from_millis(40));
        resultado = estado_trabajo(&temporal.path().join("datos/indice.db"), id);
    }
    thread::sleep(Duration::from_millis(100));
    resultado = estado_trabajo(&temporal.path().join("datos/indice.db"), id);
    let _ = proceso.kill();
    let _ = proceso.wait();
    assert_eq!(resultado, ("pendiente".into(), 1));
}

#[test]
fn servir_borra_las_subcarpetas_de_llamada_huerfanas_al_arrancar() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_config(raiz, "127.0.0.1:0");
    let ruta_config = raiz.join("alejandria.toml");
    let config = fs::read_to_string(&ruta_config).unwrap();
    fs::write(
        ruta_config,
        format!("{config}\n[escriba]\nprograma = \"cmd\"\nargumentos = []\nformato = \"texto\"\ncarpeta_trabajo = \"datos/escriba/trabajo\"\ntope_tokens_diario = 1000\n"),
    )
    .unwrap();

    let trabajo = raiz.join("datos/escriba/trabajo");
    let huerfana = trabajo.join("llamada-4242-3");
    let otra_huerfana = trabajo.join("llamada-7-0");
    for carpeta in [&huerfana, &otra_huerfana] {
        fs::create_dir_all(carpeta).unwrap();
        fs::write(carpeta.join("resto.txt"), "quedó de una llamada interrumpida").unwrap();
    }
    // Lo que no sigue el patrón `llamada-<pid>-<n>`, y un archivo con ese nombre, se conservan.
    let conservada = trabajo.join("llamada-abc-1");
    let manual = trabajo.join("trabajo-manual");
    fs::create_dir_all(&conservada).unwrap();
    fs::create_dir_all(&manual).unwrap();
    let archivo = trabajo.join("llamada-9-9");
    fs::write(&archivo, "un archivo, no una subcarpeta").unwrap();

    let mut proceso = Command::new(env!("CARGO_BIN_EXE_alejandria"))
        .current_dir(raiz)
        .arg("servir")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let limite = Instant::now() + Duration::from_secs(8);
    while (huerfana.exists() || otra_huerfana.exists()) && Instant::now() < limite {
        if let Some(estado) = proceso.try_wait().unwrap() {
            panic!("servir terminó antes de borrar las huérfanas: {estado}");
        }
        thread::sleep(Duration::from_millis(40));
    }
    let _ = proceso.kill();
    let _ = proceso.wait();

    assert!(!huerfana.exists(), "la subcarpeta huérfana debió borrarse al arrancar");
    assert!(!otra_huerfana.exists(), "la subcarpeta huérfana debió borrarse al arrancar");
    assert!(conservada.is_dir(), "una carpeta fuera del patrón se conserva");
    assert!(manual.is_dir(), "una carpeta fuera del patrón se conserva");
    assert!(archivo.is_file(), "un archivo con ese nombre no es una subcarpeta huérfana");
}

#[test]
fn servir_crea_un_registro_diario_utf8_sin_ansi() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_config(raiz, "127.0.0.1:0");
    let ruta_config = raiz.join("alejandria.toml");
    let config = fs::read_to_string(&ruta_config)
        .unwrap()
        .replace("datos = \"datos\"", "datos = \"datos de prueba\"");
    fs::write(ruta_config, config).unwrap();
    let dia = Utc::now().date_naive();
    let mut proceso = Command::new(env!("CARGO_BIN_EXE_alejandria"))
        .current_dir(raiz)
        .arg("servir")
        .env("RUST_LOG", "info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let limite = Instant::now() + Duration::from_secs(8);
    let registro = loop {
        let registro = leer_registro_diario(&raiz.join("datos de prueba"), dia);
        if registro.as_ref().is_ok_and(|bytes| {
            String::from_utf8_lossy(bytes).contains("Alejandría está escuchando")
        }) || proceso.try_wait().unwrap().is_some()
            || Instant::now() >= limite
        {
            break registro;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let _ = proceso.kill();
    proceso.wait().unwrap();
    let registro =
        registro.expect("servir debe crear el registro diario en la ruta de datos configurada");
    assert!(!registro.contains(&0x1b));
    let texto = String::from_utf8(registro).unwrap();
    assert!(texto.contains("Alejandría está escuchando"), "{texto}");
}

#[test]
fn puerto_ocupado_queda_en_el_registro_antes_de_salir() {
    let temporal = TempDir::new().unwrap();
    let ocupado = TcpListener::bind("127.0.0.1:0").unwrap();
    let direccion = ocupado.local_addr().unwrap().to_string();
    escribir_config(temporal.path(), &direccion);
    let dia = Utc::now().date_naive();
    let salida = ejecutar_cli(temporal.path(), "servir");
    assert!(!salida.status.success(), "{}", salida_texto(&salida));
    let registro = leer_registro_diario(&temporal.path().join("datos"), dia)
        .expect("el error de arranque debe quedar en el registro diario");
    let texto = String::from_utf8(registro).unwrap();
    assert!(
        texto.contains("ERROR") && texto.contains(&format!("escuchar en {direccion}")),
        "{texto}"
    );
}

#[test]
fn servir_avisa_si_falta_la_variable_del_token() {
    let temporal = TempDir::new().unwrap();
    escribir_config(temporal.path(), "0.0.0.0:0");
    let ruta = temporal.path().join("alejandria.toml");
    let variable = "ALEJANDRIA_TOKEN_PRUEBA_AUSENTE";
    let config = fs::read_to_string(&ruta).unwrap().replace(
        "\n\n[rutas]",
        &format!("\ntoken_env = \"{variable}\"\n\n[rutas]"),
    );
    fs::write(ruta, config).unwrap();
    let salida = Command::new(env!("CARGO_BIN_EXE_alejandria"))
        .current_dir(temporal.path())
        .arg("servir")
        .env_remove(variable)
        .env("RUST_LOG", "info")
        .output()
        .unwrap();
    assert!(!salida.status.success());
    let texto = salida_texto(&salida);
    assert!(
        texto.lines().any(|linea| {
            linea.contains("WARN") && linea.contains(variable) && linea.contains("sin token")
        }),
        "{texto}"
    );
}

#[test]
fn servir_sin_token_rechaza_escucha_no_local() {
    let temporal = TempDir::new().unwrap();
    escribir_config(temporal.path(), "0.0.0.0:0");
    let salida = ejecutar_cli(temporal.path(), "servir");
    assert!(!salida.status.success());
    assert!(salida_texto(&salida).contains("sin un token"));
}

async fn estado_http(
    router: axum::Router,
    puerto: u16,
    ruta: &str,
    origen: Option<&str>,
    autorizacion: Option<&str>,
) -> u16 {
    solicitar_http(router, ruta, &format!("127.0.0.1:{puerto}"), origen, autorizacion).await
}

async fn estado_host(router: axum::Router, ruta: &str, host: &str) -> u16 {
    solicitar_http(router, ruta, host, None, None).await
}

async fn solicitar_http(
    router: axum::Router,
    ruta: &str,
    host: &str,
    origen: Option<&str>,
    autorizacion: Option<&str>,
) -> u16 {
    let mut solicitud = Request::builder().uri(ruta).header("Host", host);
    let cuerpo = if ruta == "/mcp" {
        solicitud = solicitud
            .method(Method::POST)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        Body::from(
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "prueba", "version": "1"}
                }
            })
            .to_string(),
        )
    } else {
        solicitud = solicitud.method(Method::GET);
        Body::empty()
    };
    if let Some(origen) = origen {
        solicitud = solicitud.header("Origin", origen);
    }
    if let Some(autorizacion) = autorizacion {
        solicitud = solicitud.header("Authorization", autorizacion);
    }
    router
        .oneshot(solicitud.body(cuerpo).unwrap())
        .await
        .unwrap()
        .status()
        .as_u16()
}

fn leer_registro_diario(datos: &Path, dia_inicial: NaiveDate) -> std::io::Result<Vec<u8>> {
    let registros = datos.join("registros");
    let dia_actual = Utc::now().date_naive();
    fs::read(registros.join(format!("alejandria.{dia_actual}.log"))).or_else(|error| {
        if error.kind() == std::io::ErrorKind::NotFound && dia_actual != dia_inicial {
            fs::read(registros.join(format!("alejandria.{dia_inicial}.log")))
        } else {
            Err(error)
        }
    })
}

fn escribir_config(raiz: &Path, direccion: &str) {
    fs::write(
        raiz.join("alejandria.toml"),
        format!(
            "[servidor]\ndireccion = \"{direccion}\"\n\n[rutas]\ndatos = \"datos\"\n\n[vigilante]\nintervalo_conversaciones_seg = 60\nintervalo_documentos_min = 360\ndias_codex = 3\n\n[fuentes]\nclaude_code = \"fuentes/claude\"\ncodex = \"fuentes/codex\"\n\n[exclusiones]\npatrones = []\npatrones_pruebas = []\n"
        ),
    )
    .unwrap();
}

fn ejecutar_cli(raiz: &Path, comando: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_alejandria"))
        .current_dir(raiz)
        .arg(comando)
        .env("RUST_LOG", "info")
        .output()
        .unwrap()
}

fn salida_texto(salida: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&salida.stdout),
        String::from_utf8_lossy(&salida.stderr)
    )
}

fn estado_trabajo(ruta: &Path, id: i64) -> (String, i64) {
    let conexion = Connection::open(ruta).unwrap();
    conexion
        .query_row(
            "SELECT estado, intentos FROM trabajos WHERE id = ?1",
            [id],
            |fila| Ok((fila.get(0)?, fila.get(1)?)),
        )
        .unwrap()
}

fn texto_de_archivos(raiz: &Path) -> String {
    let mut contenido = String::new();
    if !raiz.exists() {
        return contenido;
    }
    for entrada in fs::read_dir(raiz).unwrap() {
        let entrada = entrada.unwrap();
        let tipo = entrada.file_type().unwrap();
        if tipo.is_dir() {
            contenido.push_str(&texto_de_archivos(&entrada.path()));
        } else if tipo.is_file() {
            contenido.push_str(&String::from_utf8_lossy(&fs::read(entrada.path()).unwrap()));
        }
    }
    contenido
}

#[test]
fn r1_un_programa_inexistente_agota_sus_intentos_y_aparece_en_avisos() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_proyecto(raiz, raiz);
    let app = app_temporal(raiz, Arc::new(alejandria::escriba::proveedor::ProveedorComando {
        programa: raiz.join("no-existe.exe").display().to_string(),
        argumentos: Vec::new(),
        entorno: Default::default(),
        carpeta_trabajo: raiz.into(),
        limite_seg: 15,
        formato: alejandria::escriba::proveedor::FormatoSalida::Texto,
    }));
    r1_registrar_acta(&app, raiz);
    // Margen bajo carga: la espera se cuenta desde el fallo real (`ahora.max(Utc::now())`), así
    // que avanzar justo la espera desde la hora de captura falla si el proceso tarda más que el
    // colchón inicial. Se parte con minutos de sobra y cada paso suma la espera más un extra.
    let mut ahora = Utc::now() + chrono::Duration::minutes(2);
    for minutos in [1, 5, 15, 60, 60, 0] {
        assert!(app.escriba.procesar_siguiente(ahora).unwrap(), "reintento a {ahora}");
        ahora += chrono::Duration::minutes(minutos) + chrono::Duration::seconds(30);
    }
    let errores = app.estado.indice.trabajos_con_error(None).unwrap();
    assert_eq!(errores.len(), 1);
    assert_eq!(errores[0].0.intentos, 6);
    let resumen = herramientas::donde_quedamos(&app.estado, "atlas").unwrap();
    assert!(resumen.contains("procesar acta A-"), "{resumen}");
    assert!(resumen.contains("iniciar proveedor"), "{resumen}");
}

#[test]
fn r1_seis_esperas_del_proveedor_aparecen_en_avisos_y_estado() {
    let temporal = TempDir::new().unwrap();
    let raiz = temporal.path();
    escribir_config(raiz, "127.0.0.1:0");
    escribir_proyecto(raiz, raiz);
    let app = app_temporal(raiz, Arc::new(alejandria::escriba::proveedor::ProveedorComando {
        programa: "powershell".into(),
        argumentos: ["-NoProfile", "-Command", "[Console]::Error.WriteLine('rate limit'); [Console]::Error.WriteLine('429'); exit 1"]
            .map(str::to_owned).into(),
        entorno: Default::default(),
        carpeta_trabajo: raiz.into(),
        limite_seg: 15,
        formato: alejandria::escriba::proveedor::FormatoSalida::Texto,
    }));
    r1_registrar_acta(&app, raiz);
    let objetivo = &app.estado.biblioteca.listar_actas("atlas").unwrap()[0].id;
    // Margen bajo carga, como en la prueba hermana: se parte varios minutos en el futuro y cada
    // hora de espera avanzada lleva dos minutos extra, para que un `powershell` lento no deje la
    // hora pedida antes del reintento programado desde el fallo real.
    let inicio = Utc::now() + chrono::Duration::minutes(5);
    for n in 0..6 {
        let ahora = inicio + chrono::Duration::minutes(62 * n);
        assert!(app.escriba.procesar_siguiente(ahora).unwrap());
        assert!(!app.escriba.procesar_siguiente(ahora + chrono::Duration::minutes(59)).unwrap());
        let resumen = herramientas::donde_quedamos(&app.estado, "atlas").unwrap();
        let aviso = format!("El escriba no puede procesar {objetivo} desde");
        if n == 5 {
            let linea = resumen.lines().find(|linea| linea.contains(&aviso)).expect(&resumen);
            let fecha = inicio.with_timezone(&chrono::Local).format("%Y-%m-%d");
            assert!(linea.contains(&format!("{aviso} {fecha}")), "{linea}");
            assert!(linea.contains("rate limit 429. Se reintenta cada hora."), "{linea}");
        } else {
            assert!(!resumen.contains(&aviso), "{resumen}");
        }
    }
    let salida = ejecutar_cli(raiz, "estado");
    let texto = salida_texto(&salida);
    assert!(salida.status.success(), "{texto}");
    assert!(texto.lines().any(|linea| linea == "Trabajos esperando al proveedor: 1"), "{texto}");
    assert!(texto.lines().any(|linea| linea == "Trabajos con error: 0"), "{texto}");
}

fn r1_registrar_acta(app: &App, raiz: &Path) {
    herramientas::registrar_acta(&app.estado, "codex", ParamsActa {
        proyecto: "atlas".into(),
        modelo: "modelo-prueba".into(),
        carpeta: raiz.to_string_lossy().into_owned(),
        que_hice: "Registré un acta para el escriba.".into(),
        por_que: String::new(),
        verificacion: String::new(),
        pendiente: String::new(),
        archivos: None,
        ideas: None,
        sesion: None,
    }).unwrap();
}
