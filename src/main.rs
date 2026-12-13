use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use chrono::{Local, Utc};
use clap::{Parser, Subcommand};
use tracing::{Level, Subscriber};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer, prelude::*};

use alejandria::app::{self, App};
use alejandria::config::{Config, Idioma};
use alejandria::escriba::proveedor::Proveedor;
use alejandria::escriba::selector::SelectorProveedor;
use alejandria::init::{self, OpcionesInit, OpcionesProyectoInit};
use alejandria::proyectos::cargar_proyectos;
use alejandria::reconstruccion;
use alejandria::secretos::Filtro;

#[derive(Parser)]
#[command(name = "alejandria", about = "Local project documentation library and MCP memory")]
struct Cli {
    #[command(subcommand)]
    comando: Comando,
}

#[derive(Subcommand)]
enum Comando {
    /// Start the library, HTTP server (MCP + Web UI), watcher, and scribe workers.
    Servir,
    /// Rebuild the SQLite FTS5 index from the library and project documents.
    Reindexar,
    /// Import all past conversations across project locations (not only recent ones).
    Importar,
    /// Generate or refresh a project's card (`FICHA.md`).
    Ficha { slug: String },
    /// Show the scribe queue, errors, active profile, and today's token usage.
    Estado,
    /// Reopen failed jobs by record/objective id, or all with `--todos`.
    Reintentar {
        #[arg(value_name = "ID")]
        id: Option<String>,
        #[arg(long, conflicts_with = "id")]
        todos: bool,
        /// Limit reopened jobs to a specific project slug.
        #[arg(long, value_name = "SLUG")]
        proyecto: Option<String>,
    },
    /// Rebuild project history: estimate token cost, approve a budget, or inspect progress.
    Reconstruir {
        slug: String,
        /// Build inventory and batches and print the token cost estimate.
        #[arg(long)]
        estimar: bool,
        /// Approve history reconstruction with this total token budget.
        #[arg(long, value_name = "TOKENS", conflicts_with = "estimar")]
        aprobar: Option<u64>,
        /// Clear previous rebuilt output before re-estimating.
        #[arg(long, requires = "estimar")]
        rehacer: bool,
    },
    /// List configured scribe model profiles or switch the active profile.
    Modelo {
        /// Profile id defined under `[escriba.perfiles]`. Omit to list available profiles.
        #[arg(value_name = "PERFIL")]
        perfil: Option<String>,
    },
    /// Generate `alejandria.toml`, detect local agent logs, and optionally register a project.
    Init {
        /// Default language (`en` or `es`).
        #[arg(long, alias = "language", value_name = "LANG")]
        idioma: Option<String>,
        /// Loopback HTTP/MCP bind address.
        #[arg(long, alias = "address", default_value = "127.0.0.1:8090")]
        direccion: String,
        /// Folder for library Markdown, SQLite index, scribe work, and logs.
        #[arg(long, alias = "data", default_value = "datos")]
        datos: String,
        /// Optional repository or folder path to register as a project.
        #[arg(long, alias = "project", value_name = "PATH")]
        proyecto: Option<PathBuf>,
        /// Display name for the registered project (requires `--proyecto`).
        #[arg(long, alias = "name", requires = "proyecto")]
        nombre: Option<String>,
        /// Slug for the registered project (requires `--proyecto`).
        #[arg(long, requires = "proyecto")]
        slug: Option<String>,
        /// Comma-separated components for the project (requires `--proyecto`).
        #[arg(long, alias = "components", value_delimiter = ',', requires = "proyecto")]
        componentes: Vec<String>,
        /// Primary Git branch for the project (requires `--proyecto`).
        #[arg(long, alias = "branch", requires = "proyecto")]
        rama: Option<String>,
        /// Overwrite existing `alejandria.toml` or `proyecto.toml`.
        #[arg(long, alias = "force")]
        forzar: bool,
    },
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    if matches!(&cli.comando, Comando::Reintentar { id: None, todos: false, .. }) {
        eprintln!("Indica el id de un acta o usa --todos.");
        return Ok(ExitCode::FAILURE);
    }
    let raiz = env::current_dir().context("obtener la carpeta actual")?;
    let hogar = hogar_usuario();
    if let Comando::Init {
        idioma,
        direccion,
        datos,
        proyecto,
        nombre,
        slug,
        componentes,
        rama,
        forzar,
    } = cli.comando
    {
        return match ejecutar_init(
            &raiz,
            hogar,
            idioma,
            direccion,
            datos,
            proyecto,
            nombre,
            slug,
            componentes,
            rama,
            forzar,
        ) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(error) => {
                eprintln!("{error:#}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    let ruta_config = raiz.join("alejandria.toml");
    let config = Config::cargar(&ruta_config)?;
    let datos = config.resolver(&raiz, &hogar, &config.rutas.datos);
    let registros = configurar_registros(&datos)?;
    registrar_panicos();

    let codigo = match ejecutar(cli, &config, &raiz, &hogar) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::FAILURE
        }
    };
    drop(registros);
    Ok(codigo)
}

#[tokio::main]
async fn ejecutar(cli: Cli, config: &Config, raiz: &Path, hogar: &Path) -> Result<()> {
    match cli.comando {
        Comando::Servir => {
            let token = token_configurado(config)?;
            validar_direccion(&config.servidor.direccion, token.as_deref())?;
            let (app, selector) = armar_app_con_selector(config, raiz, hogar)?;
            servir_con_selector(config, app, Some(selector), token).await
        }
        Comando::Reindexar => {
            let app = armar_app(config, raiz, hogar)?;
            let cantidad = app::reindexar(&app)?;
            println!("Documentos indexados: {cantidad}");
            Ok(())
        }
        Comando::Importar => {
            let app = armar_app(config, raiz, hogar)?;
            let copiadas = app.vigilante.pasada_historica()?;
            println!("Conversaciones copiadas: {copiadas}");
            Ok(())
        }
        Comando::Ficha { slug } => {
            let (app, selector) = armar_app_con_selector(config, raiz, hogar)?;
            if !selector.esta_configurado() {
                bail!("El escriba no está configurado; define [escriba] antes de generar fichas.");
            }
            let uso = app.escriba.generar_ficha(&slug)?;
            println!(
                "Ficha de {slug} actualizada ({} tokens de entrada, {} de salida).",
                uso.tokens_entrada, uso.tokens_salida
            );
            Ok(())
        }
        Comando::Estado => {
            let (app, selector) = armar_app_con_selector(config, raiz, hogar)?;
            mostrar_estado(&app, &selector)
        }
        Comando::Modelo { perfil } => {
            let selector = SelectorProveedor::desde_config(config, raiz, hogar)?;
            if !selector.esta_configurado() {
                println!(
                    "El escriba no está configurado; añade [escriba] o [escriba.perfiles.*] en alejandria.toml."
                );
                return Ok(());
            }
            match perfil {
                Some(id) => {
                    selector.seleccionar(&id)?;
                    println!("Perfil activo del escriba cambiado a: {id}");
                }
                None => {
                    let resumen = selector.resumen();
                    for item in &resumen.perfiles {
                        let marca = if item.activo { "*" } else { " " };
                        let clave = match (&item.api_key_env, item.api_key_lista) {
                            (Some(var), true) => format!(" · {var} lista"),
                            (Some(var), false) => format!(" · falta {var}"),
                            (None, _) => String::new(),
                        };
                        println!(
                            "{marca} {} — {} [{}] ({}){clave}",
                            item.id, item.etiqueta, item.tipo, item.detalle
                        );
                    }
                }
            }
            Ok(())
        }
        Comando::Reintentar { id, todos, proyecto } => {
            let app = armar_app(config, raiz, hogar)?;
            let objetivo = if todos { None } else { id.as_deref() };
            let cantidad = app
                .estado
                .indice
                .reintentar_trabajos_de(objetivo, proyecto.as_deref())?;
            println!("Se reprogramaron {cantidad} trabajos en error.");
            Ok(())
        }
        Comando::Reconstruir { slug, estimar, aprobar, rehacer } => {
            let app = armar_app(config, raiz, hogar)?;
            let biblioteca = app.estado.biblioteca.raiz();
            let Some(proyecto) = cargar_proyectos(biblioteca)?
                .into_iter()
                .find(|proyecto| proyecto.slug == slug)
            else {
                bail!("No hay ningún proyecto {slug} en la biblioteca.");
            };
            let indice = &app.estado.indice;
            let datos = &app.escriba.datos;
            if rehacer {
                let rehecho = app.escriba.rehacer_reconstruccion(&proyecto)?;
                println!(
                    "Reconstrucción anterior borrada: {} cambios, {} ideas, {} decisiones, {} componentes{}.",
                    rehecho.cambios,
                    rehecho.ideas,
                    rehecho.decisiones,
                    rehecho.componentes,
                    if rehecho.ficha { " y la ficha" } else { "" }
                );
            }
            if estimar {
                let plan = reconstruccion::estimar(indice, biblioteca, &proyecto, datos, Utc::now())?;
                println!("{}", reconstruccion::informe_estimacion(&plan));
            } else if let Some(tokens) = aprobar {
                let encolados = reconstruccion::aprobar(indice, &proyecto, datos, tokens, Utc::now())?;
                println!("Trabajos encolados: {encolados}");
            } else {
                match reconstruccion::progreso(indice, datos, &slug)? {
                    Some(linea) => println!("{linea}"),
                    None => println!(
                        "No hay una reconstrucción aprobada de {slug}: usa --estimar y después --aprobar <tokens>."
                    ),
                }
            }
            Ok(())
        }
        Comando::Init { .. } => {
            unreachable!("Comando::Init se ejecuta antes de cargar la configuración")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ejecutar_init(
    raiz: &Path,
    hogar: PathBuf,
    idioma: Option<String>,
    direccion: String,
    datos: String,
    proyecto: Option<PathBuf>,
    nombre: Option<String>,
    slug: Option<String>,
    componentes: Vec<String>,
    rama: Option<String>,
    forzar: bool,
) -> Result<()> {
    let idioma = match idioma.as_deref() {
        Some(codigo) => Idioma::desde_codigo(codigo)
            .with_context(|| format!("idioma no soportado '{codigo}'; usa 'en' o 'es'"))?,
        None => Idioma::En,
    };

    let proyecto = proyecto.map(|ruta| OpcionesProyectoInit {
        ruta,
        nombre,
        slug,
        componentes,
        rama_principal: rama,
    });

    let hogar_opt = (!hogar.as_os_str().is_empty()).then_some(hogar);
    let resultado = init::inicializar(&OpcionesInit {
        raiz: raiz.to_path_buf(),
        hogar: hogar_opt,
        idioma,
        direccion,
        datos,
        forzar,
        proyecto,
    })?;

    if resultado.config_sobrescrita {
        println!("Overwrote configuration: {}", resultado.ruta_config.display());
    } else if resultado.config_creada {
        println!("Created configuration: {}", resultado.ruta_config.display());
    } else {
        println!("Using existing configuration: {}", resultado.ruta_config.display());
    }

    println!(
        "Detected agent logs (read-only): claude_code={}, codex={}, opencode={}, antigravity={}",
        resultado.fuentes.claude_code,
        resultado.fuentes.codex,
        resultado.fuentes.opencode,
        resultado.fuentes.antigravity
    );

    if let Some(p) = resultado.proyecto {
        let accion = if p.sobrescrito { "Updated" } else { "Registered" };
        println!(
            "{accion} project '{}' ({}, type={}): {}",
            p.nombre,
            p.slug,
            p.tipo,
            p.ruta_archivo.display()
        );
        if !p.documentos_ficha.is_empty() {
            println!("  Card seed docs: {}", p.documentos_ficha.join(", "));
        }
    } else {
        println!("Next step: run `alejandria init --project <path>` to register a repository, then `alejandria servir`.");
    }

    Ok(())
}

fn armar_app(config: &Config, raiz: &Path, hogar: &Path) -> Result<App> {
    let (app, _) = armar_app_con_selector(config, raiz, hogar)?;
    Ok(app)
}

fn armar_app_con_selector(
    config: &Config,
    raiz: &Path,
    hogar: &Path,
) -> Result<(App, Arc<SelectorProveedor>)> {
    let selector = Arc::new(SelectorProveedor::desde_config(config, raiz, hogar)?);
    let proveedor: Arc<dyn Proveedor> = selector.clone();
    let app = app::armar(config, raiz, hogar, proveedor)?;
    Ok((app, selector))
}

#[allow(dead_code)]
async fn servir(config: &Config, app: App, token: Option<String>) -> Result<()> {
    servir_con_selector(config, app, None, token).await
}

async fn servir_con_selector(
    config: &Config,
    app: App,
    selector: Option<Arc<SelectorProveedor>>,
    token: Option<String>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(&config.servidor.direccion)
        .await
        .with_context(|| format!("escuchar en {}", config.servidor.direccion))?;
    let direccion = listener
        .local_addr()
        .context("obtener la dirección de escucha")?;

    // Con el puerto ya tomado no corre otra instancia: toda subcarpeta `llamada-<pid>-<n>` que
    // quede en la carpeta de trabajo es de una llamada interrumpida. Se borra ahora, antes de
    // soltar a los trabajadores, para no tocar ninguna llamada de este proceso.
    match app.escriba.proveedor.borrar_llamadas_huerfanas() {
        Ok(0) => {}
        Ok(borradas) => {
            tracing::info!(borradas, "Se borraron subcarpetas de trabajo huérfanas al iniciar");
        }
        Err(error) => {
            tracing::error!("Falló el borrado de subcarpetas huérfanas al iniciar: {error:#}")
        }
    }

    // Los trabajos interrumpidos se restauran antes de que el trabajador pueda tomar la cola.
    let recuperados = app.estado.indice.recuperar_en_curso()?;
    if recuperados > 0 {
        tracing::info!(recuperados, "Se restauraron trabajos interrumpidos");
    }
    match app.escriba.barrer_actas_huerfanas() {
        Ok(encoladas) if encoladas > 0 => {
            tracing::info!(encoladas, "Se encolaron actas sin trabajo vivo al iniciar");
        }
        Ok(_) => {}
        Err(error) => tracing::error!("Falló el barrido inicial de actas: {error:#}"),
    }
    // Una reconstrucción aprobada que quedó sin trabajo vivo (el servidor se detuvo entre terminar
    // un trabajo y encolar la fase siguiente, por ejemplo) vuelve a avanzar.
    match app.escriba.avanzar_reconstrucciones() {
        Ok(encolados) if encolados > 0 => {
            tracing::info!(encolados, "Se encolaron trabajos de reconstrucción al iniciar");
        }
        Ok(_) => {}
        Err(error) => tracing::error!("Falló el avance inicial de las reconstrucciones: {error:#}"),
    }
    let (detener_tx, detener_rx) = tokio::sync::watch::channel(false);
    let detener_escriba = Arc::new(AtomicBool::new(false));
    let barrido = iniciar_barrido_periodico(Arc::clone(&app.escriba), detener_rx.clone());

    let escriba_activo = selector
        .as_ref()
        .is_some_and(|sel| sel.esta_configurado())
        || config.escriba.is_some();
    let hilos_escriba = if escriba_activo {
        Arc::clone(&app.escriba).correr_hasta(Arc::clone(&detener_escriba))
    } else {
        tracing::warn!(
            "El escriba no está configurado; las actas quedarán pendientes de procesar"
        );
        Vec::new()
    };

    let vigilante = Arc::clone(&app.vigilante);
    let tarea_vigilante = tokio::spawn(async move { vigilante.correr_hasta(detener_rx).await });

    tracing::info!(%direccion, "Alejandría está escuchando");
    let resultado = axum::serve(
        listener,
        app::router_con_opciones(
            app.estado,
            selector,
            config.idioma,
            token,
            direccion.port(),
        ),
    )
    .with_graceful_shutdown(esperar_senal_parada())
    .await;

    tracing::info!("Deteniendo Alejandría limpiamente…");
    let _ = detener_tx.send(true);
    detener_escriba.store(true, Ordering::Relaxed);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), tarea_vigilante).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), barrido).await;
    let _ = tokio::task::spawn_blocking(move || {
        for hilo in hilos_escriba {
            let _ = hilo.join();
        }
    })
    .await;
    resultado?;
    Ok(())
}

async fn esperar_senal_parada() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminar = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminar = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminar => {},
    }
}

fn mostrar_estado(app: &App, selector: &SelectorProveedor) -> Result<()> {
    let pendientes = app.estado.indice.trabajos_pendientes()?;
    let errores = app.estado.indice.trabajos_con_error(None)?;
    let esperan_proveedor = app.estado.indice.cantidad_trabajos_esperando_proveedor()?;
    let uso = app.estado.indice.uso_del_dia(Local::now().date_naive())?;
    println!("Trabajos pendientes: {pendientes}");
    println!("Trabajos con error: {}", errores.len());
    println!("Trabajos esperando al proveedor: {esperan_proveedor}");
    println!(
        "Uso de hoy: {} tokens de entrada, {} de salida.",
        uso.tokens_entrada, uso.tokens_salida
    );
    match uso.costo_usd {
        Some(costo) => println!("Costo de hoy: {costo:.4} USD"),
        None => println!("Costo de hoy: sin datos"),
    }
    for proyecto in cargar_proyectos(app.estado.biblioteca.raiz())? {
        if let Some(linea) = reconstruccion::progreso(&app.estado.indice, &app.escriba.datos, &proyecto.slug)? {
            println!("{linea}");
        }
    }
    let resumen = selector.resumen();
    if let Some(activo) = resumen.perfiles.iter().find(|perfil| perfil.activo) {
        println!(
            "Escriba activo: {} ({}) [{}]",
            activo.etiqueta, activo.id, activo.tipo
        );
    } else {
        println!("El escriba no está configurado; los trabajos quedan pendientes de procesar.");
    }
    Ok(())
}

fn iniciar_barrido_periodico(
    escriba: Arc<alejandria::escriba::Escriba>,
    mut detener: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut intervalo = tokio::time::interval(std::time::Duration::from_secs(10 * 60));
        intervalo.tick().await;
        loop {
            tokio::select! {
                _ = detener.changed() => {
                    if *detener.borrow() {
                        break;
                    }
                }
                _ = intervalo.tick() => {
                    let actas = Arc::clone(&escriba);
                    match tokio::task::spawn_blocking(move || actas.barrer_actas_huerfanas()).await {
                        Ok(Ok(encoladas)) if encoladas > 0 => {
                            tracing::info!(encoladas, "Se encolaron actas sin trabajo vivo en el barrido periódico");
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => tracing::error!("Falló el barrido periódico de actas: {error:#}"),
                        Err(error) => tracing::error!("Falló el hilo del barrido de actas: {error}"),
                    }
                    let reconstrucciones = Arc::clone(&escriba);
                    match tokio::task::spawn_blocking(move || reconstrucciones.avanzar_reconstrucciones()).await {
                        Ok(Ok(encolados)) if encolados > 0 => {
                            tracing::info!(encolados, "Se encolaron trabajos de reconstrucción en el barrido periódico");
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => tracing::error!("Falló el avance periódico de las reconstrucciones: {error:#}"),
                        Err(error) => tracing::error!("Falló el hilo del avance de las reconstrucciones: {error}"),
                    }
                }
            }
        }
    })
}

fn token_configurado(config: &Config) -> Result<Option<String>> {
    let Some(nombre) = config.servidor.token_env.as_deref() else {
        return Ok(None);
    };
    match env::var(nombre) {
        Ok(token) if !token.trim().is_empty() => Ok(Some(token)),
        Ok(_) => bail!("La variable de entorno del token está vacía."),
        Err(env::VarError::NotPresent) => {
            tracing::warn!(
                "La variable de entorno {nombre} no está definida; el servidor no arrancará sin token."
            );
            bail!("La variable de entorno {nombre} no está definida; define el token o quita `token_env` de alejandria.toml.")
        }
        Err(error) => Err(error).with_context(|| format!("leer la variable de entorno {nombre}")),
    }
}

fn validar_direccion(direccion: &str, token: Option<&str>) -> Result<()> {
    if token.is_some() {
        return Ok(());
    }
    let Some((host, puerto)) = direccion.rsplit_once(':') else {
        bail!("La dirección del servidor no tiene un puerto válido.");
    };
    let _puerto = puerto
        .parse::<u16>()
        .context("el puerto del servidor debe estar entre 0 y 65535")?;
    let host_local = host == "127.0.0.1" || host == "localhost" || host == "[::1]";
    if !host_local {
        bail!(
            "El servidor solo puede escuchar en 127.0.0.1, localhost o [::1] sin un token, para evitar exponer la biblioteca a la red."
        );
    }
    Ok(())
}

fn hogar_usuario() -> PathBuf {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn configurar_registros(datos: &Path) -> Result<WorkerGuard> {
    let carpeta = datos.join("registros");
    crear_carpeta_registros(&carpeta)?;
    let archivo = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("alejandria")
        .filename_suffix("log")
        .max_log_files(30)
        .build(&carpeta)
        .with_context(|| format!("abrir los registros en {}", carpeta.display()))?;
    let (escritor, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .lossy(false)
        .finish(archivo);
    let filtro = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filtro)
        .with(capa_registro(escritor, false))
        .with(capa_registro(io::stderr, io::stderr().is_terminal()))
        .try_init()
        .map_err(|error| anyhow::anyhow!("iniciar los registros: {error}"))?;
    Ok(guard)
}

fn crear_carpeta_registros(carpeta: &Path) -> Result<()> {
    fs::create_dir_all(carpeta)
        .with_context(|| format!("crear la carpeta de registros {}", carpeta.display()))
}

struct MakeEscritorFiltrado<M>(M);

struct EscritorFiltrado<W: Write> {
    interno: W,
    bufer: Vec<u8>,
}

impl<W: Write> EscritorFiltrado<W> {
    fn volcar(&mut self) -> io::Result<()> {
        if self.bufer.is_empty() {
            return Ok(());
        }
        let texto = String::from_utf8_lossy(&self.bufer);
        let filtrado = Filtro::nuevo().filtrar(&texto).texto;
        self.bufer.clear();
        self.interno.write_all(filtrado.as_bytes())
    }
}

impl<W: Write> Write for EscritorFiltrado<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bufer.extend_from_slice(bytes);
        if self.bufer.ends_with(b"\n") {
            self.volcar()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.volcar()?;
        self.interno.flush()
    }
}

impl<W: Write> Drop for EscritorFiltrado<W> {
    fn drop(&mut self) {
        let _ = self.volcar();
    }
}

impl<'a, M> MakeWriter<'a> for MakeEscritorFiltrado<M>
where
    M: MakeWriter<'a>,
{
    type Writer = EscritorFiltrado<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        EscritorFiltrado {
            interno: self.0.make_writer(),
            bufer: Vec::new(),
        }
    }
}

fn capa_registro<S, W>(escritor: W, ansi: bool) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    tracing_subscriber::fmt::layer()
        .with_writer(MakeEscritorFiltrado(escritor))
        .with_ansi(ansi)
        .with_filter(filter_fn(|metadatos| {
            // rmcp puede registrar argumentos crudos antes de que el filtro de secretos los procese.
            let objetivo = metadatos.target();
            let es_rmcp = objetivo == "rmcp" || objetivo.starts_with("rmcp::");
            !es_rmcp || *metadatos.level() <= Level::INFO
        }))
}

fn registrar_panicos() {
    let anterior = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mensaje = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("sin mensaje");
        if let Some(ubicacion) = info.location() {
            tracing::error!(%ubicacion, "Pánico: {mensaje}");
        } else {
            tracing::error!("Pánico (ubicación desconocida): {mensaje}");
        }
        anterior(info);
    }));
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct RegistroEnMemoria(Arc<Mutex<Vec<u8>>>);

    impl Write for RegistroEnMemoria {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn registro_limita_eventos_y_spans_de_rmcp_a_info() {
        let salida = RegistroEnMemoria::default();
        let escritor = salida.clone();
        let suscriptor = tracing_subscriber::registry()
            .with(EnvFilter::new("trace,rmcp::service=trace"))
            .with(capa_registro(move || escritor.clone(), false));
        let _activo = tracing::subscriber::set_default(suscriptor);

        let span = tracing::debug_span!(target: "rmcp::service", "span_reservado");
        let _dentro = span.enter();
        tracing::debug!(target: "rmcp::service", "detalle reservado");
        tracing::info!(target: "rmcp::service", "información pública");
        tracing::debug!(target: "rmcp_auxiliar", "detalle de otro objetivo");

        let bytes = salida.0.lock().unwrap();
        let texto = std::str::from_utf8(&bytes).unwrap();
        assert!(texto.contains("información pública"), "{texto}");
        assert!(texto.contains("detalle de otro objetivo"), "{texto}");
        assert!(!texto.contains("detalle reservado"), "{texto}");
        assert!(!texto.contains("span_reservado"), "{texto}");
    }

    #[test]
    fn crea_la_carpeta_de_registros_antes_de_abrir_el_appender() {
        let temporal = tempfile::tempdir().unwrap();
        let carpeta = temporal.path().join("datos/registros");

        crear_carpeta_registros(&carpeta).unwrap();

        assert!(carpeta.is_dir());
    }

    #[tokio::test]
    async fn servir_registra_un_fallo_del_barrido_y_sigue_escuchando() {
        let temporal = tempfile::tempdir().unwrap();
        let raiz = temporal.path();
        let config: Config = toml::from_str(r#"
            [servidor]
            direccion = "127.0.0.1:0"
            [rutas]
            datos = "datos"
            [vigilante]
            intervalo_conversaciones_seg = 60
            intervalo_documentos_min = 360
            dias_codex = 3
            [fuentes]
            claude_code = "fuentes/claude"
            codex = "fuentes/codex"
            [exclusiones]
            patrones = []
            patrones_pruebas = []
        "#).unwrap();
        let app = armar_app(&config, raiz, raiz).unwrap();
        let proyecto = app.escriba.biblioteca.raiz().join("piloto");
        fs::create_dir(&proyecto).unwrap();
        fs::write(proyecto.join("proyecto.toml"), "nombre = 'Piloto'\nslug = 'piloto'\n").unwrap();
        fs::write(proyecto.join("actas"), "").unwrap();

        let registro = RegistroEnMemoria::default();
        let escritor = registro.clone();
        let suscriptor = tracing_subscriber::registry()
            .with(capa_registro(move || escritor.clone(), false));
        let _activo = tracing::subscriber::set_default(suscriptor);
        let resultado = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            servir(&config, app, None),
        ).await;

        assert!(resultado.is_err(), "servir terminó: {resultado:?}");
        let bytes = registro.0.lock().unwrap();
        let texto = std::str::from_utf8(&bytes).unwrap();
        assert!(texto.lines().any(|linea| linea.contains("ERROR") && linea.contains("barrido")), "{texto}");
        assert!(texto.contains("Alejandría está escuchando"), "{texto}");
    }

    #[test]
    fn reintentar_acepta_un_id_o_todos_pero_no_ambos() {
        let cli = Cli::try_parse_from(["alejandria", "reintentar", "A-1"]).unwrap();
        assert!(matches!(cli.comando, Comando::Reintentar { id: Some(id), todos: false, proyecto: None } if id == "A-1"));

        let cli = Cli::try_parse_from(["alejandria", "reintentar", "--todos"]).unwrap();
        assert!(matches!(cli.comando, Comando::Reintentar { id: None, todos: true, proyecto: None }));

        let cli = Cli::try_parse_from(["alejandria", "reintentar", "L0001", "--proyecto", "atlas"]).unwrap();
        assert!(matches!(
            cli.comando,
            Comando::Reintentar { id: Some(id), todos: false, proyecto: Some(proyecto) }
                if id == "L0001" && proyecto == "atlas"
        ));

        assert!(Cli::try_parse_from(["alejandria", "reintentar", "A-1", "--todos"]).is_err());
    }

    #[test]
    fn reconstruir_acepta_estimar_o_aprobar_pero_no_ambos() {
        let cli = Cli::try_parse_from(["alejandria", "reconstruir", "demo", "--estimar"]).unwrap();
        assert!(matches!(
            cli.comando,
            Comando::Reconstruir { slug, estimar: true, aprobar: None, .. } if slug == "demo"
        ));

        let cli = Cli::try_parse_from(["alejandria", "reconstruir", "demo", "--aprobar", "250000"]).unwrap();
        assert!(matches!(
            cli.comando,
            Comando::Reconstruir { estimar: false, aprobar: Some(250_000), .. }
        ));

        let cli = Cli::try_parse_from(["alejandria", "reconstruir", "demo"]).unwrap();
        assert!(matches!(cli.comando, Comando::Reconstruir { estimar: false, aprobar: None, .. }));

        assert!(
            Cli::try_parse_from(["alejandria", "reconstruir", "demo", "--estimar", "--aprobar", "1"]).is_err()
        );

        // `--rehacer` solo tiene sentido junto con `--estimar`.
        let cli = Cli::try_parse_from(["alejandria", "reconstruir", "demo", "--estimar", "--rehacer"]).unwrap();
        assert!(matches!(cli.comando, Comando::Reconstruir { estimar: true, rehacer: true, .. }));
        assert!(Cli::try_parse_from(["alejandria", "reconstruir", "demo", "--rehacer"]).is_err());
    }

    #[test]
    fn modelo_acepta_perfil_opcional() {
        let sin_perfil = Cli::try_parse_from(["alejandria", "modelo"]).unwrap();
        assert!(matches!(sin_perfil.comando, Comando::Modelo { perfil: None }));

        let con_perfil = Cli::try_parse_from(["alejandria", "modelo", "ollama_local"]).unwrap();
        assert!(matches!(
            con_perfil.comando,
            Comando::Modelo { perfil: Some(p) } if p == "ollama_local"
        ));
    }

    #[test]
    fn init_acepta_flags_de_config_y_proyecto() {
        let basico = Cli::try_parse_from(["alejandria", "init"]).unwrap();
        assert!(matches!(
            basico.comando,
            Comando::Init {
                idioma: None,
                proyecto: None,
                forzar: false,
                ..
            }
        ));

        let completo = Cli::try_parse_from([
            "alejandria",
            "init",
            "--language",
            "es",
            "--address",
            "127.0.0.1:9090",
            "--data",
            "datos_local",
            "--project",
            "../mi-repo",
            "--name",
            "Mi Repo",
            "--slug",
            "mi-repo",
            "--components",
            "api,web",
            "--branch",
            "main",
            "--force",
        ])
        .unwrap();
        assert!(matches!(
            completo.comando,
            Comando::Init {
                idioma: Some(idioma),
                direccion,
                datos,
                proyecto: Some(proyecto),
                nombre: Some(nombre),
                slug: Some(slug),
                componentes,
                rama: Some(rama),
                forzar: true,
            } if idioma == "es"
                && direccion == "127.0.0.1:9090"
                && datos == "datos_local"
                && proyecto == Path::new("../mi-repo")
                && nombre == "Mi Repo"
                && slug == "mi-repo"
                && componentes == vec!["api", "web"]
                && rama == "main"
        ));

        assert!(Cli::try_parse_from(["alejandria", "init", "--name", "SinProyecto"]).is_err());
    }

    #[test]
    fn capa_registro_filtra_secretos_antes_de_escribir() {
        let salida = RegistroEnMemoria::default();
        let escritor = salida.clone();
        let suscriptor = tracing_subscriber::registry()
            .with(EnvFilter::new("info"))
            .with(capa_registro(move || escritor.clone(), false));
        let _activo = tracing::subscriber::set_default(suscriptor);

        tracing::error!("fallo con Authorization: Bearer canarioLOG1234567890 y password=CANARIO_LOG");

        let bytes = salida.0.lock().unwrap();
        let texto = std::str::from_utf8(&bytes).unwrap();
        assert!(!texto.contains("canarioLOG1234567890"), "{texto}");
        assert!(!texto.contains("CANARIO_LOG"), "{texto}");
        assert!(texto.contains("[secreto eliminado: bearer]"), "{texto}");
        assert!(texto.contains("[secreto eliminado: contrasena]"), "{texto}");
    }

    #[test]
    fn token_env_ausente_falla_cerrado_incluso_en_loopback() {
        let variable = "ALEJANDRIA_TOKEN_LOOPBACK_AUSENTE_PRUEBA";
        let config: Config = toml::from_str(&format!(
            r#"
            [servidor]
            direccion = "127.0.0.1:8090"
            token_env = "{variable}"
            [rutas]
            datos = "datos"
            [vigilante]
            intervalo_conversaciones_seg = 60
            intervalo_documentos_min = 360
            dias_codex = 3
            [fuentes]
            claude_code = "fuentes/claude"
            codex = "fuentes/codex"
            [exclusiones]
            patrones = []
            patrones_pruebas = []
            "#
        ))
        .unwrap();
        assert!(token_configurado(&config).is_err());
    }
}
