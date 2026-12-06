use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use tracing::{Level, Subscriber};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer, prelude::*};

use alejandria::app::{self, App};
use alejandria::config::Config;
use alejandria::escriba::proveedor::{Proveedor, ProveedorComando, Respuesta};

#[derive(Parser)]
#[command(name = "alejandria", about = "Biblioteca local de documentación de proyectos")]
struct Cli {
    #[command(subcommand)]
    comando: Comando,
}

#[derive(Subcommand)]
enum Comando {
    /// Inicia la biblioteca, el servidor HTTP y sus trabajadores.
    Servir,
    /// Reconstruye el índice a partir de la biblioteca y sus documentos.
    Reindexar,
    /// Genera la ficha actual de un proyecto.
    Ficha { slug: String },
    /// Muestra la cola de trabajo y el uso del día.
    Estado,
    /// Reabre trabajos en error por id de acta, o todos con `--todos`.
    Reintentar {
        #[arg(value_name = "ID")]
        id: Option<String>,
        #[arg(long, conflicts_with = "id")]
        todos: bool,
    },
}

struct ProveedorNoConfigurado;

impl Proveedor for ProveedorNoConfigurado {
    fn nombre(&self) -> String {
        "sin configurar".into()
    }

    fn completar(&self, _instrucciones: &str) -> Result<Respuesta> {
        bail!("El escriba no está configurado")
    }
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    if matches!(&cli.comando, Comando::Reintentar { id: None, todos: false }) {
        eprintln!("Indica el id de un acta o usa --todos.");
        return Ok(ExitCode::FAILURE);
    }
    let raiz = env::current_dir().context("obtener la carpeta actual")?;
    let ruta_config = raiz.join("alejandria.toml");
    let config = Config::cargar(&ruta_config)?;
    let hogar = hogar_usuario();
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
            let app = armar_app(config, raiz, hogar)?;
            servir(config, app, token).await
        }
        Comando::Reindexar => {
            let app = armar_app(config, raiz, hogar)?;
            let cantidad = app::reindexar(&app)?;
            println!("Documentos indexados: {cantidad}");
            Ok(())
        }
        Comando::Ficha { slug } => {
            if config.escriba.is_none() {
                bail!("El escriba no está configurado; instala el CLI antes de generar fichas.");
            }
            let app = armar_app(config, raiz, hogar)?;
            let uso = app.escriba.generar_ficha(&slug)?;
            println!(
                "Ficha de {slug} actualizada ({} tokens de entrada, {} de salida).",
                uso.tokens_entrada, uso.tokens_salida
            );
            Ok(())
        }
        Comando::Estado => {
            let app = armar_app(config, raiz, hogar)?;
            mostrar_estado(&app, config.escriba.is_some())
        }
        Comando::Reintentar { id, todos } => {
            let app = armar_app(config, raiz, hogar)?;
            let objetivo = if todos { None } else { id.as_deref() };
            let cantidad = app.estado.indice.reintentar_trabajos(objetivo)?;
            println!("Se reprogramaron {cantidad} trabajos en error.");
            Ok(())
        }
    }
}

fn armar_app(config: &Config, raiz: &Path, hogar: &Path) -> Result<App> {
    let proveedor: Arc<dyn Proveedor> = match config.escriba.as_ref() {
        Some(escriba) => Arc::new(ProveedorComando::desde(escriba, config, raiz)),
        None => Arc::new(ProveedorNoConfigurado),
    };
    app::armar(config, raiz, hogar, proveedor)
}

async fn servir(config: &Config, app: App, token: Option<String>) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(&config.servidor.direccion)
        .await
        .with_context(|| format!("escuchar en {}", config.servidor.direccion))?;
    let direccion = listener
        .local_addr()
        .context("obtener la dirección de escucha")?;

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
    iniciar_barrido_periodico(Arc::clone(&app.escriba));

    if config.escriba.is_some() {
        Arc::clone(&app.escriba).correr();
    } else {
        tracing::warn!(
            "El escriba no está configurado; las actas quedarán pendientes de procesar"
        );
    }

    let vigilante = Arc::clone(&app.vigilante);
    tokio::spawn(async move { vigilante.correr().await });

    tracing::info!(%direccion, "Alejandría está escuchando");
    axum::serve(listener, app::router(app.estado, token, direccion.port())).await?;
    Ok(())
}

fn mostrar_estado(app: &App, escriba_configurado: bool) -> Result<()> {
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
    if !escriba_configurado {
        println!("El escriba no está configurado; los trabajos quedan pendientes de procesar.");
    }
    Ok(())
}

fn iniciar_barrido_periodico(escriba: Arc<alejandria::escriba::Escriba>) {
    tokio::spawn(async move {
        let mut intervalo = tokio::time::interval(std::time::Duration::from_secs(10 * 60));
        intervalo.tick().await;
        loop {
            intervalo.tick().await;
            let escriba = Arc::clone(&escriba);
            match tokio::task::spawn_blocking(move || escriba.barrer_actas_huerfanas()).await {
                Ok(Ok(encoladas)) if encoladas > 0 => {
                    tracing::info!(encoladas, "Se encolaron actas sin trabajo vivo en el barrido periódico");
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::error!("Falló el barrido periódico de actas: {error:#}"),
                Err(error) => tracing::error!("Falló el hilo del barrido de actas: {error}"),
            }
        }
    });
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
                "La variable de entorno {nombre} no está definida; el servidor corre sin token."
            );
            Ok(None)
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
    let host_local = host == "127.0.0.1" || host == "localhost";
    if !host_local {
        bail!(
            "El servidor solo puede escuchar en 127.0.0.1 o localhost sin un token, para evitar exponer la biblioteca a la red."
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

fn capa_registro<S, W>(escritor: W, ansi: bool) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    tracing_subscriber::fmt::layer()
        .with_writer(escritor)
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
        assert!(matches!(cli.comando, Comando::Reintentar { id: Some(id), todos: false } if id == "A-1"));

        let cli = Cli::try_parse_from(["alejandria", "reintentar", "--todos"]).unwrap();
        assert!(matches!(cli.comando, Comando::Reintentar { id: None, todos: true }));

        assert!(Cli::try_parse_from(["alejandria", "reintentar", "A-1", "--todos"]).is_err());
    }
}
