use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use alejandria::biblioteca::Biblioteca;
use alejandria::config::{
    Config, ConfigExclusiones, ConfigFuentes, ConfigRutas, ConfigServidor, ConfigVigilante,
};
use alejandria::conversaciones::{Conversacion, Lector, LectorClaudeCode, LectorCodex};
use alejandria::indice::Indice;
use alejandria::proyectos::normalizar;
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::vigilante::Vigilante;
use anyhow::{Result, bail};
use chrono::Local;
use regex::RegexSet;

fn fixture(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(nombre)
}

fn config(datos: &Path, patrones: Vec<String>) -> Config {
    Config {
        idioma: alejandria::config::Idioma::Es,
        servidor: ConfigServidor {
            direccion: "127.0.0.1:0".to_owned(),
            token_env: None,
        },
        rutas: ConfigRutas {
            datos: datos.to_string_lossy().into_owned(),
        },
        vigilante: ConfigVigilante {
            intervalo_conversaciones_seg: 60,
            intervalo_documentos_min: 360,
            dias_codex: 3,
        },
        fuentes: ConfigFuentes {
            claude_code: String::new(),
            codex: String::new(),
            opencode: None,
            antigravity: None,
        },
        exclusiones: ConfigExclusiones {
            patrones,
            patrones_pruebas: vec!["cargo test".to_owned(), "pytest".to_owned()],
        },
        escriba: None,
    }
}

fn escribir_proyecto(raiz: &Path) {
    let carpeta = raiz.join("motor-de-datos");
    fs::create_dir_all(&carpeta).unwrap();
    fs::write(
        carpeta.join("proyecto.toml"),
        r#"
nombre = "Motor de Datos"
slug = "motor-de-datos"

[[ubicaciones]]
ruta = "D:/Trabajo/Motor de Datos"
tipo = "carpeta"
"#,
    )
    .unwrap();
}

fn barras(ruta: &Path) -> String {
    ruta.to_string_lossy().replace('\\', "/")
}

/// Escribe `<raiz>/<slug>/proyecto.toml` con las ubicaciones (ruta, tipo), los extras y las
/// exclusiones dadas.
fn registrar_proyecto(
    raiz: &Path,
    slug: &str,
    ubicaciones: &[(&Path, &str)],
    extras: &[String],
    exclusiones: &[&str],
) {
    let carpeta = raiz.join(slug);
    fs::create_dir_all(&carpeta).unwrap();
    let lista = |valores: Vec<String>| {
        valores
            .iter()
            .map(|valor| format!("\"{valor}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut texto = format!(
        "nombre = \"{slug}\"\nslug = \"{slug}\"\ndocumentos_extra = [{}]\nexclusiones = [{}]\n",
        lista(extras.to_vec()),
        lista(exclusiones.iter().map(|e| (*e).to_owned()).collect()),
    );
    for (ruta, tipo) in ubicaciones {
        texto.push_str(&format!(
            "\n[[ubicaciones]]\nruta = \"{}\"\ntipo = \"{tipo}\"\n",
            barras(ruta)
        ));
    }
    fs::write(carpeta.join("proyecto.toml"), texto).unwrap();
}

/// El id que el vigilante da a un documento: la ruta absoluta normalizada.
fn id_doc(ruta: &Path) -> String {
    format!("doc:{}", normalizar(&ruta.to_string_lossy()))
}

fn vigilante(
    temporal: &Path,
    lectores: Vec<Box<dyn Lector>>,
    patrones: Vec<String>,
) -> Vigilante {
    let raiz_datos = temporal.join("datos");
    let raiz_biblioteca = raiz_datos.join("biblioteca");
    fs::create_dir_all(&raiz_biblioteca).unwrap();
    let config = config(&raiz_datos, patrones.clone());
    let filtro = Arc::new(Filtro::nuevo());
    let biblioteca = Biblioteca::abrir(&raiz_biblioteca, filtro.clone()).unwrap();
    let indice = Indice::abrir(&raiz_datos.join("indice.db")).unwrap();
    let exclusiones = Exclusiones::desde(&patrones, temporal).unwrap();

    Vigilante {
        biblioteca,
        indice,
        filtro,
        exclusiones,
        lectores,
        config,
        datos: raiz_datos,
    }
}

fn git_temporal(carpeta: &Path, argumentos: &[&str]) {
    let salida = Command::new("git")
        .arg("-C")
        .arg(carpeta)
        .args(argumentos)
        .output()
        .unwrap();
    assert!(
        salida.status.success(),
        "git {argumentos:?}: {}",
        String::from_utf8_lossy(&salida.stderr)
    );
}

/// Escritor que acumula lo que registra `tracing`, para comprobar los avisos.
#[derive(Clone, Default)]
struct Registro(Arc<Mutex<Vec<u8>>>);

impl io::Write for Registro {
    fn write(&mut self, datos: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(datos);
        Ok(datos.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capturar_avisos<T>(accion: impl FnOnce() -> T) -> (T, String) {
    let registro = Registro::default();
    let escritor = registro.clone();
    let suscriptor = tracing_subscriber::fmt()
        .with_writer(move || escritor.clone())
        .with_ansi(false)
        .finish();
    let resultado = tracing::subscriber::with_default(suscriptor, accion);
    let texto = String::from_utf8_lossy(&registro.0.lock().unwrap()).into_owned();
    (resultado, texto)
}

/// Lector cuyos archivos nunca se pueden leer; cuenta cuántas veces se lo intentó.
struct LectorQueFalla {
    archivos: Vec<PathBuf>,
    intentos: Arc<AtomicUsize>,
}

impl Lector for LectorQueFalla {
    fn herramienta(&self) -> &'static str {
        "falso"
    }

    fn candidatos(&self, _ubicaciones: &[String]) -> Result<Vec<PathBuf>> {
        Ok(self.archivos.clone())
    }

    fn leer(&self, archivo: &Path, _pruebas: &RegexSet) -> Result<Option<Conversacion>> {
        self.intentos.fetch_add(1, Ordering::SeqCst);
        bail!("archivo ilegible: {}", archivo.display())
    }
}

#[test]
fn vigilante_copia_solo_lo_del_proyecto() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    escribir_proyecto(&raiz_biblioteca);

    let raiz_claude = temporal.path().join("fuentes/claude");
    let carpeta_claude = raiz_claude.join("D--Trabajo-Motor-de-Datos");
    fs::create_dir_all(&carpeta_claude).unwrap();
    fs::copy(
        fixture("claude_code_min.jsonl"),
        carpeta_claude.join("en-proyecto.jsonl"),
    )
    .unwrap();

    let raiz_codex = temporal.path().join("fuentes/codex");
    let hoy = Local::now().date_naive();
    let carpeta_codex = raiz_codex
        .join(hoy.format("%Y").to_string())
        .join(hoy.format("%m").to_string())
        .join(hoy.format("%d").to_string());
    fs::create_dir_all(&carpeta_codex).unwrap();
    let contenido = fs::read_to_string(fixture("codex_min.jsonl")).unwrap();
    let mut lineas: Vec<String> = contenido.lines().map(str::to_owned).collect();
    let mut primera: serde_json::Value = serde_json::from_str(&lineas[0]).unwrap();
    primera["payload"]["cwd"] = serde_json::Value::String("C:\\otra".to_owned());
    lineas[0] = primera.to_string();
    fs::write(carpeta_codex.join("fuera.jsonl"), lineas.join("\n") + "\n").unwrap();

    let lectores: Vec<Box<dyn Lector>> = vec![
        Box::new(LectorClaudeCode { raiz: raiz_claude }),
        Box::new(LectorCodex {
            raiz: raiz_codex,
            archivadas: None,
            dias: 3,
        }),
    ];
    let vigilante = vigilante(temporal.path(), lectores, vec![]);

    assert_eq!(vigilante.pasada_conversaciones().unwrap(), 1);
    assert_eq!(vigilante.pasada_conversaciones().unwrap(), 0);
    assert!(vigilante
        .indice
        .obtener("conv:claude_code:en-proyecto")
        .unwrap()
        .is_some());
    assert!(vigilante
        .indice
        .obtener("conv:codex:sesion-codex")
        .unwrap()
        .is_none());
}

#[test]
fn pasada_historica_copia_sesiones_viejas() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    escribir_proyecto(&raiz_biblioteca);

    // Una sesión de hace 30 días, con el `cwd` dentro del proyecto.
    let raiz_codex = temporal.path().join("fuentes/codex");
    let carpeta_codex = raiz_codex.join("2026/01/02");
    fs::create_dir_all(&carpeta_codex).unwrap();
    let contenido = fs::read_to_string(fixture("codex_min.jsonl")).unwrap();
    let mut lineas: Vec<String> = contenido.lines().map(str::to_owned).collect();
    let mut primera: serde_json::Value = serde_json::from_str(&lineas[0]).unwrap();
    primera["payload"]["cwd"] = serde_json::Value::String(r"D:\Trabajo\Motor de Datos\src".to_owned());
    lineas[0] = primera.to_string();
    let vieja = carpeta_codex.join("rollout-vieja.jsonl");
    fs::write(&vieja, lineas.join("\n") + "\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&vieja)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(30 * 86_400))
        .unwrap();

    let lectores: Vec<Box<dyn Lector>> = vec![Box::new(LectorCodex {
        raiz: raiz_codex,
        archivadas: None,
        dias: 3,
    })];
    let vigilante = vigilante(temporal.path(), lectores, vec![]);

    assert_eq!(vigilante.pasada_conversaciones().unwrap(), 0);
    assert_eq!(vigilante.pasada_historica().unwrap(), 1);
    assert!(raiz_biblioteca
        .join("motor-de-datos/conversaciones/codex/sesion-codex.md")
        .is_file());
    assert!(vigilante
        .indice
        .obtener("conv:codex:sesion-codex")
        .unwrap()
        .is_some());
    // La firma no cambió: la segunda pasada no copia nada.
    assert_eq!(vigilante.pasada_historica().unwrap(), 0);
}

#[test]
fn conversacion_con_error_no_detiene_la_pasada() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    escribir_proyecto(&raiz_biblioteca);

    let raiz_claude = temporal.path().join("fuentes/claude");
    let carpeta_claude = raiz_claude.join("D--Trabajo-Motor-de-Datos");
    fs::create_dir_all(&carpeta_claude).unwrap();
    // Un candidato que es una carpeta, no un archivo.
    fs::create_dir_all(carpeta_claude.join("0-carpeta.jsonl")).unwrap();
    // La sesión termina en espacio: `guardar_copia` rechaza el nombre y devuelve un error.
    let con_error = carpeta_claude.join("1-falla .jsonl");
    fs::copy(fixture("claude_code_min.jsonl"), &con_error).unwrap();
    fs::copy(
        fixture("claude_code_min.jsonl"),
        carpeta_claude.join("2-bueno.jsonl"),
    )
    .unwrap();

    // Un lector que viene antes y cuyo único archivo no se puede leer.
    let carpeta_falsa = temporal.path().join("fuentes/falso");
    fs::create_dir_all(&carpeta_falsa).unwrap();
    let ilegible = carpeta_falsa.join("ilegible.jsonl");
    fs::write(&ilegible, "{}\n").unwrap();
    let intentos = Arc::new(AtomicUsize::new(0));

    let lectores: Vec<Box<dyn Lector>> = vec![
        Box::new(LectorQueFalla {
            archivos: vec![carpeta_falsa.join("no-existe.jsonl"), ilegible.clone()],
            intentos: intentos.clone(),
        }),
        Box::new(LectorClaudeCode { raiz: raiz_claude }),
    ];
    let vigilante = vigilante(temporal.path(), lectores, vec![]);

    assert_eq!(vigilante.pasada_conversaciones().unwrap(), 1);
    assert!(vigilante
        .indice
        .obtener("conv:claude_code:2-bueno")
        .unwrap()
        .is_some());
    // Los archivos con error quedan marcados: no se reintentan hasta que cambien.
    assert!(vigilante
        .indice
        .lectura("falso", &ilegible.to_string_lossy())
        .unwrap()
        .is_some());
    assert!(vigilante
        .indice
        .lectura("claude_code", &con_error.to_string_lossy())
        .unwrap()
        .is_some());
    assert_eq!(intentos.load(Ordering::SeqCst), 1);

    assert_eq!(vigilante.pasada_conversaciones().unwrap(), 0);
    assert_eq!(intentos.load(Ordering::SeqCst), 1);
}

#[test]
fn documentos_respetan_exclusiones() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    escribir_proyecto(&raiz_biblioteca);
    let raiz_proyecto = temporal.path().join("proyecto");
    fs::create_dir_all(raiz_proyecto.join("docs")).unwrap();
    fs::create_dir_all(raiz_proyecto.join("runtime")).unwrap();
    fs::write(raiz_proyecto.join("docs/a.md"), "Documento indexable").unwrap();
    fs::write(raiz_proyecto.join("runtime/b.md"), "Documento excluido").unwrap();
    fs::write(raiz_proyecto.join(".env.md"), "token = privado").unwrap();

    let project_toml = raiz_biblioteca.join("motor-de-datos/proyecto.toml");
    let texto = fs::read_to_string(&project_toml).unwrap().replace(
        "ruta = \"D:/Trabajo/Motor de Datos\"",
        &format!("ruta = {:?}", raiz_proyecto.to_string_lossy()),
    );
    fs::write(project_toml, texto).unwrap();

    let vigilante = vigilante(
        temporal.path(),
        Vec::new(),
        vec!["**/.env*".to_owned(), "**/runtime/**".to_owned()],
    );

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);
    assert!(vigilante
        .indice
        .obtener(&id_doc(&raiz_proyecto.join("docs/a.md")))
        .unwrap()
        .is_some());
    assert!(vigilante
        .indice
        .obtener(&id_doc(&raiz_proyecto.join("runtime/b.md")))
        .unwrap()
        .is_none());
    assert!(vigilante
        .indice
        .obtener(&id_doc(&raiz_proyecto.join(".env.md")))
        .unwrap()
        .is_none());
}

#[test]
fn documentos_de_proyectos_distintos_no_se_pisan() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyectos = [("uno", temporal.path().join("uno")), ("dos", temporal.path().join("dos"))];
    for (slug, raiz) in &proyectos {
        fs::create_dir_all(raiz.join("docs")).unwrap();
        fs::write(raiz.join("README.md"), format!("Léeme de {slug}")).unwrap();
        fs::write(raiz.join("docs/a.md"), format!("Guía de {slug}")).unwrap();
        registrar_proyecto(&raiz_biblioteca, slug, &[(raiz, "carpeta")], &[], &[]);
    }
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 4);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);

    for (slug, raiz) in &proyectos {
        for relativa in ["README.md", "docs/a.md"] {
            let documento = vigilante
                .indice
                .obtener(&id_doc(&raiz.join(relativa)))
                .unwrap()
                .unwrap_or_else(|| panic!("falta {slug}/{relativa}"));
            assert_eq!(documento.proyecto, *slug);
            assert_eq!(documento.ruta, relativa);
            assert!(documento.cuerpo.contains(slug), "{}", documento.cuerpo);
        }
    }
}

#[test]
fn documentos_de_ubicaciones_distintas_no_se_pisan() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let principal = temporal.path().join("principal");
    let worktree = temporal.path().join("worktree");
    for raiz in [&principal, &worktree] {
        fs::create_dir_all(raiz.join("docs")).unwrap();
        fs::write(raiz.join("README.md"), "Léeme").unwrap();
        fs::write(raiz.join("docs/a.md"), "Guía").unwrap();
    }
    registrar_proyecto(
        &raiz_biblioteca,
        "atlas",
        &[(&principal, "carpeta"), (&worktree, "carpeta")],
        &[],
        &[],
    );
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 4);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);
    for raiz in [&principal, &worktree] {
        for relativa in ["README.md", "docs/a.md"] {
            let documento = vigilante
                .indice
                .obtener(&id_doc(&raiz.join(relativa)))
                .unwrap()
                .unwrap_or_else(|| panic!("falta {}", raiz.join(relativa).display()));
            assert_eq!(documento.ruta, relativa);
        }
    }
}

#[test]
fn extras_fuera_de_las_ubicaciones_se_indexan() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyecto = temporal.path().join("proyecto");
    let descargas = temporal.path().join("descargas");
    fs::create_dir_all(proyecto.join("docs")).unwrap();
    fs::create_dir_all(descargas.join("privado")).unwrap();
    fs::write(proyecto.join("docs/a.md"), "Documento del proyecto").unwrap();
    fs::write(
        descargas.join("Plan Maestro.md"),
        "Plan maestro\npassword = ContraseñaMuySecreta123\n",
    )
    .unwrap();
    fs::write(descargas.join("privado/x.md"), "Excluido por la configuración global").unwrap();
    fs::write(descargas.join("saltar.md"), "Excluido por el proyecto").unwrap();
    let extras = vec![
        barras(&descargas.join("Plan Maestro.md")),
        barras(&descargas.join("no-existe.md")),
        barras(&descargas.join("privado/x.md")),
        barras(&descargas.join("saltar.md")),
        // Relativo: se busca dentro de cada ubicación.
        "docs/a.md".to_owned(),
        "docs/tampoco-existe.md".to_owned(),
    ];
    registrar_proyecto(
        &raiz_biblioteca,
        "atlas",
        &[(&proyecto, "carpeta")],
        &extras,
        &["**/saltar.md"],
    );
    let vigilante = vigilante(
        temporal.path(),
        Vec::new(),
        vec!["**/privado/**".to_owned()],
    );

    assert_eq!(vigilante.pasada_documentos().unwrap(), 2);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);

    let plan = vigilante
        .indice
        .obtener(&id_doc(&descargas.join("Plan Maestro.md")))
        .unwrap()
        .expect("el extra absoluto fuera de las ubicaciones debe indexarse");
    assert_eq!(plan.ruta, barras(&descargas.join("Plan Maestro.md")));
    assert_eq!(plan.proyecto, "atlas");
    assert!(plan.cuerpo.contains("Plan maestro"));
    assert!(!plan.cuerpo.contains("ContraseñaMuySecreta123"), "{}", plan.cuerpo);
    for omitido in ["privado/x.md", "saltar.md"] {
        assert!(vigilante
            .indice
            .obtener(&id_doc(&descargas.join(omitido)))
            .unwrap()
            .is_none());
    }
    // El documento de la ubicación aparece una sola vez, con su ruta relativa.
    let local = vigilante
        .indice
        .obtener(&id_doc(&proyecto.join("docs/a.md")))
        .unwrap()
        .unwrap();
    assert_eq!(local.ruta, "docs/a.md");
}

#[test]
fn exclusion_invalida_de_un_proyecto_no_detiene_a_los_demas() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let malo = temporal.path().join("malo");
    let bueno = temporal.path().join("bueno");
    for raiz in [&malo, &bueno] {
        fs::create_dir_all(raiz).unwrap();
        fs::write(raiz.join("README.md"), "Léeme").unwrap();
    }
    // `[` es un patrón sin cerrar.
    registrar_proyecto(&raiz_biblioteca, "a-malo", &[(&malo, "carpeta")], &[], &["["]);
    registrar_proyecto(&raiz_biblioteca, "b-bueno", &[(&bueno, "carpeta")], &[], &[]);
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);
    assert!(vigilante
        .indice
        .obtener(&id_doc(&bueno.join("README.md")))
        .unwrap()
        .is_some());
    assert!(vigilante
        .indice
        .obtener(&id_doc(&malo.join("README.md")))
        .unwrap()
        .is_none());
}

#[test]
fn documento_de_mas_de_2_mb_avisa_una_sola_vez() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyecto = temporal.path().join("proyecto");
    fs::create_dir_all(&proyecto).unwrap();
    fs::write(proyecto.join("grande.md"), vec![b'a'; 2 * 1024 * 1024 + 1]).unwrap();
    fs::write(proyecto.join("chico.md"), "Documento chico").unwrap();
    registrar_proyecto(&raiz_biblioteca, "uno", &[(&proyecto, "carpeta")], &[], &[]);
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    let ((primera, segunda), avisos) = capturar_avisos(|| {
        (
            vigilante.pasada_documentos().unwrap(),
            vigilante.pasada_documentos().unwrap(),
        )
    });

    assert_eq!((primera, segunda), (1, 0));
    assert_eq!(avisos.matches("más de 2 MB").count(), 1, "{avisos}");
    assert!(vigilante
        .indice
        .obtener(&id_doc(&proyecto.join("grande.md")))
        .unwrap()
        .is_none());
}

#[test]
fn documento_que_no_es_utf8_se_indexa() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyecto = temporal.path().join("proyecto");
    fs::create_dir_all(&proyecto).unwrap();
    // Latin-1: `ó` es el byte 0xF3, que no es UTF-8 válido.
    fs::write(proyecto.join("latin1.md"), b"Canci\xF3n de prueba").unwrap();
    registrar_proyecto(&raiz_biblioteca, "uno", &[(&proyecto, "carpeta")], &[], &[]);
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);

    let documento = vigilante
        .indice
        .obtener(&id_doc(&proyecto.join("latin1.md")))
        .unwrap()
        .unwrap();
    assert!(documento.cuerpo.starts_with("Canci"), "{}", documento.cuerpo);
    assert!(documento.cuerpo.ends_with("n de prueba"), "{}", documento.cuerpo);
}

#[test]
fn nunca_indexa_la_carpeta_de_datos() {
    let temporal = tempfile::tempdir().unwrap();
    // Alejandría registrada como proyecto: su carpeta contiene `datos/`.
    let raiz = temporal.path();
    let raiz_biblioteca = raiz.join("datos/biblioteca");
    let acta = raiz_biblioteca.join("alejandria/actas/A-1.md");
    let copia = raiz_biblioteca.join("alejandria/conversaciones/claude_code/s.md");
    // Un extra dentro de `datos/` tampoco entra.
    registrar_proyecto(
        &raiz_biblioteca,
        "alejandria",
        &[(raiz, "carpeta")],
        &[barras(&acta)],
        &[],
    );
    fs::create_dir_all(raiz.join("docs")).unwrap();
    fs::write(raiz.join("docs/a.md"), "Documento del proyecto").unwrap();
    for ruta in [&acta, &copia] {
        fs::create_dir_all(ruta.parent().unwrap()).unwrap();
        fs::write(ruta, "Acta o copia generada por Alejandría").unwrap();
    }
    // Un lector cuyo único archivo está dentro de `datos/`.
    let dentro_de_datos = raiz.join("datos/fuente.jsonl");
    fs::write(&dentro_de_datos, "{}\n").unwrap();
    let intentos = Arc::new(AtomicUsize::new(0));
    let lectores: Vec<Box<dyn Lector>> = vec![Box::new(LectorQueFalla {
        archivos: vec![dentro_de_datos],
        intentos: intentos.clone(),
    })];
    let vigilante = vigilante(raiz, lectores, vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);
    assert!(vigilante
        .indice
        .obtener(&id_doc(&raiz.join("docs/a.md")))
        .unwrap()
        .is_some());
    for ruta in [&acta, &copia] {
        assert!(vigilante.indice.obtener(&id_doc(ruta)).unwrap().is_none());
    }
    assert_eq!(vigilante.pasada_conversaciones().unwrap(), 0);
    assert_eq!(intentos.load(Ordering::SeqCst), 0);
}

#[test]
fn ubicacion_git_indexa_solo_lo_que_git_no_ignora() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let repo = temporal.path().join("repo");
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::create_dir_all(repo.join("ignorada")).unwrap();
    git_temporal(&repo, &["init", "-b", "main"]);
    fs::write(repo.join(".gitignore"), "ignorada/\n").unwrap();
    fs::write(repo.join("docs/a.md"), "Documento indexable").unwrap();
    fs::write(repo.join("ignorada/b.md"), "Documento ignorado por git").unwrap();
    fs::write(repo.join("README.txt"), "Léeme").unwrap();
    fs::write(repo.join("notas.txt"), "No es un documento").unwrap();
    registrar_proyecto(&raiz_biblioteca, "atlas", &[(&repo, "git")], &[], &[]);
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 2);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);

    for presente in ["docs/a.md", "README.txt"] {
        let documento = vigilante
            .indice
            .obtener(&id_doc(&repo.join(presente)))
            .unwrap()
            .unwrap_or_else(|| panic!("falta {presente}"));
        assert_eq!(documento.ruta, presente);
    }
    for ausente in ["ignorada/b.md", "notas.txt"] {
        assert!(vigilante
            .indice
            .obtener(&id_doc(&repo.join(ausente)))
            .unwrap()
            .is_none());
    }
}

#[test]
fn ubicacion_git_no_aporta_documentos_de_repos_anidados() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let repo = temporal.path().join("repo");
    let anidado = repo.join("copia");
    fs::create_dir_all(&anidado).unwrap();
    git_temporal(&repo, &["init", "-b", "main"]);
    git_temporal(&anidado, &["init", "-b", "main"]);
    fs::write(repo.join("README.txt"), "Léeme").unwrap();
    fs::write(anidado.join("b.md"), "Documento del repo anidado").unwrap();
    registrar_proyecto(&raiz_biblioteca, "atlas", &[(&repo, "git")], &[], &[]);
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);
    assert!(vigilante
        .indice
        .obtener(&id_doc(&anidado.join("b.md")))
        .unwrap()
        .is_none());
}

#[test]
fn ubicacion_git_con_error_de_git_se_recorre_como_carpeta() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let repo = temporal.path().join("repo");
    fs::create_dir_all(repo.join("docs")).unwrap();
    // Un `.git` que apunta a la nada: git falla en esta ubicación.
    fs::write(repo.join(".git"), "gitdir: no-existe\n").unwrap();
    fs::write(repo.join("docs/a.md"), "Documento indexable").unwrap();
    registrar_proyecto(&raiz_biblioteca, "atlas", &[(&repo, "git")], &[], &[]);
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    let (indexados, avisos) = capturar_avisos(|| vigilante.pasada_documentos().unwrap());

    assert_eq!(indexados, 1);
    assert!(avisos.contains("WARN"), "{avisos}");
    assert!(vigilante
        .indice
        .obtener(&id_doc(&repo.join("docs/a.md")))
        .unwrap()
        .is_some());
}

#[test]
fn ubicacion_git_dentro_de_una_carpeta_la_recorre_git() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyecto = temporal.path().join("proyecto");
    let worktree = proyecto.join("worktrees/atlas");
    fs::create_dir_all(worktree.join("docs")).unwrap();
    fs::create_dir_all(worktree.join("ignorada")).unwrap();
    git_temporal(&worktree, &["init", "-b", "main"]);
    fs::write(worktree.join(".gitignore"), "ignorada/\n").unwrap();
    fs::write(worktree.join("docs/a.md"), "Documento del worktree").unwrap();
    fs::write(worktree.join("ignorada/b.md"), "Ignorado por git").unwrap();
    fs::write(proyecto.join("README.md"), "Léeme del proyecto").unwrap();
    registrar_proyecto(
        &raiz_biblioteca,
        "atlas",
        &[(&proyecto, "carpeta"), (&worktree, "git")],
        &[],
        &[],
    );
    let vigilante = vigilante(temporal.path(), Vec::new(), vec![]);

    // La carpeta exterior no recorre lo que es de la ubicación git interior.
    assert_eq!(vigilante.pasada_documentos().unwrap(), 2);
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);
    let raiz = vigilante
        .indice
        .obtener(&id_doc(&proyecto.join("README.md")))
        .unwrap()
        .unwrap();
    assert_eq!(raiz.ruta, "README.md");
    let interior = vigilante
        .indice
        .obtener(&id_doc(&worktree.join("docs/a.md")))
        .unwrap()
        .unwrap();
    assert_eq!(interior.ruta, "docs/a.md");
    assert!(vigilante
        .indice
        .obtener(&id_doc(&worktree.join("ignorada/b.md")))
        .unwrap()
        .is_none());
}

/// Crea `<proyecto>/handoffs/demo.zip` con `tar.exe -a -cf` a partir de los archivos dados
/// (rutas relativas al proyecto) y después los borra: lo que se indexe tiene que salir del zip.
#[cfg(windows)]
fn crear_zip_de_traspaso(proyecto: &Path, archivos: &[(&str, &[u8])]) {
    fs::create_dir_all(proyecto.join("handoffs")).unwrap();
    for (nombre, contenido) in archivos {
        let ruta = proyecto.join(nombre);
        fs::create_dir_all(ruta.parent().unwrap()).unwrap();
        fs::write(ruta, contenido).unwrap();
    }
    let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/tar.exe");
    let salida = Command::new(tar)
        .current_dir(proyecto)
        .args(["-a", "-cf", "handoffs/demo.zip"])
        .args(archivos.iter().map(|(nombre, _)| *nombre))
        .output()
        .unwrap();
    assert!(salida.status.success(), "{}", String::from_utf8_lossy(&salida.stderr));
    for (nombre, _) in archivos {
        fs::remove_file(proyecto.join(nombre)).unwrap();
    }
}

/// Registra el proyecto `demo` con una ubicación `carpeta`, `exclusiones` y los zips de `handoffs/`.
#[cfg(windows)]
fn registrar_proyecto_con_zips(raiz_biblioteca: &Path, proyecto: &Path, exclusiones: &str) {
    let carpeta = raiz_biblioteca.join("demo");
    fs::create_dir_all(&carpeta).unwrap();
    fs::write(
        carpeta.join("proyecto.toml"),
        format!(
            "nombre = \"Demo\"\nslug = \"demo\"\nexclusiones = [{exclusiones}]\n\n\
             [[ubicaciones]]\nruta = \"{}\"\ntipo = \"carpeta\"\n\n\
             [reconstruccion]\nzips = [\"handoffs/**/*.zip\"]\n",
            barras(proyecto)
        ),
    )
    .unwrap();
}

#[cfg(windows)]
#[test]
fn zip_lee_solo_md_y_txt_filtrados() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyecto = temporal.path().join("proyecto");
    // Canarios reutilizados de `tests/secretos.rs`.
    crear_zip_de_traspaso(
        &proyecto,
        &[
            ("notas.md", b"Notas de traspaso\nghp_CANARIOabcdefghijklmnopqrstuvwxyz0123\n"),
            (".env", b"AWS=AKIACANARIO123456789\n"),
            ("datos.bin", &[0u8, 159, 146, 150]),
        ],
    );
    registrar_proyecto_con_zips(&raiz_biblioteca, &proyecto, "");
    let vigilante = vigilante(temporal.path(), Vec::new(), vec!["**/.env*".to_owned()]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);
    // La firma del zip evita releerlo.
    assert_eq!(vigilante.pasada_documentos().unwrap(), 0);

    let id = format!("{}!notas.md", id_doc(&proyecto.join("handoffs/demo.zip")));
    let notas = vigilante.indice.obtener(&id).unwrap().expect("falta el miembro notas.md");
    assert!(notas.cuerpo.contains("Notas de traspaso"), "{}", notas.cuerpo);
    assert!(notas.cuerpo.contains("[secreto eliminado"), "{}", notas.cuerpo);
    let documentos = vigilante.indice.documentos_de_proyecto("demo").unwrap();
    assert_eq!(documentos.len(), 1, "{documentos:#?}");
    for documento in &documentos {
        assert!(!documento.id.contains(".env") && !documento.id.contains("datos.bin"), "{}", documento.id);
        assert!(!documento.cuerpo.contains("ghp_CANARIO"), "{}", documento.cuerpo);
        assert!(!documento.cuerpo.contains("AKIACANARIO"), "{}", documento.cuerpo);
    }
}

#[cfg(windows)]
#[test]
fn zip_respeta_las_exclusiones_de_carpetas_y_archivos() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let proyecto = temporal.path().join("proyecto");
    crear_zip_de_traspaso(
        &proyecto,
        &[
            ("ok.md", b"Notas que entran"),
            // `**/private` excluye la carpeta en disco; dentro del zip tiene que valer igual.
            ("private/notas.md", b"Notas de una carpeta excluida"),
            ("borrador.md", b"Excluido por un patron de archivo del proyecto"),
        ],
    );
    registrar_proyecto_con_zips(&raiz_biblioteca, &proyecto, "\"**/borrador.md\"");
    let vigilante = vigilante(temporal.path(), Vec::new(), vec!["**/private".to_owned()]);

    assert_eq!(vigilante.pasada_documentos().unwrap(), 1);

    let ids: Vec<String> = vigilante
        .indice
        .documentos_de_proyecto("demo")
        .unwrap()
        .into_iter()
        .map(|documento| documento.id)
        .collect();
    assert_eq!(ids, [format!("{}!ok.md", id_doc(&proyecto.join("handoffs/demo.zip")))]);
}

#[test]
fn conversacion_sin_proyecto_registrado_no_se_marca_como_leida() {
    let temporal = tempfile::tempdir().unwrap();
    let raiz_biblioteca = temporal.path().join("datos/biblioteca");
    let raiz_claude = temporal.path().join("fuentes/claude");
    let carpeta_claude = raiz_claude.join("D--Trabajo-Motor-de-Datos");
    fs::create_dir_all(&carpeta_claude).unwrap();
    let sesion = carpeta_claude.join("sesion-tardia.jsonl");
    fs::copy(fixture("claude_code_min.jsonl"), &sesion).unwrap();

    let v = vigilante(
        temporal.path(),
        vec![Box::new(LectorClaudeCode { raiz: raiz_claude.clone() })],
        vec![],
    );
    // Sin proyecto registrado, no se copia pero tampoco se envenena `lecturas`.
    assert_eq!(v.pasada_conversaciones().unwrap(), 0);
    assert!(v.indice.lectura("claude_code", &sesion.to_string_lossy()).unwrap().is_none());

    // Al registrar el proyecto después, la siguiente pasada la copia sin reintentos ni hacks.
    escribir_proyecto(&raiz_biblioteca);
    assert_eq!(v.pasada_conversaciones().unwrap(), 1);
    assert!(v.indice.obtener("conv:claude_code:sesion-tardia").unwrap().is_some());
}
