use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::{Duration, SystemTime};
use std::thread;

use alejandria::biblioteca::Biblioteca;
use alejandria::documento::{parsear, serializar};
use alejandria::modelo::*;
use alejandria::secretos::Filtro;
use chrono::{TimeZone, Utc};
use tempfile::TempDir;

const PROYECTO: &str = "Proyecto con tilde á";
const CANARIO: &str = "ghp_CANARIOabcdefghijklmnopqrstuvwxyz0123";

fn biblioteca() -> (TempDir, Biblioteca) {
    let dir = TempDir::new().unwrap();
    let biblioteca = Biblioteca::abrir(dir.path(), Arc::new(Filtro::nuevo())).unwrap();
    (dir, biblioteca)
}

fn git(raiz: &Path, args: &[&str]) -> String {
    assert!(raiz.join(".git").is_dir());
    let salida = Command::new("git").arg("-C").arg(raiz)
        .args(["-c", "user.name=Alejandría", "-c", "user.email=alejandria@local",
               "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args).output().unwrap();
    assert!(salida.status.success(), "{}", String::from_utf8_lossy(&salida.stderr));
    String::from_utf8(salida.stdout).unwrap().trim_end().to_owned()
}

fn acta() -> Acta {
    Acta {
        id: String::new(), proyecto: PROYECTO.into(),
        fecha: Utc.with_ymd_and_hms(2026, 12, 5, 15, 30, 12).unwrap(),
        agente: Agente { herramienta: "Codex".into(), modelo: None },
        cliente_mcp: "Codex".into(), carpeta: "src".into(), que_hice: "Una prueba".into(),
        por_que: String::new(), verificacion_declarada: String::new(), pendiente: String::new(),
        archivos_declarados: vec![], ideas: String::new(), sesion: None,
        ubicacion: Ubicacion { carpeta: "src".into(), rama: None, commit: None,
            integracion: EstadoIntegracion::SoloEnCopiaDeTrabajo },
        archivos_git: vec![], archivos_sin_commit: 0, secretos_eliminados: 0,
    }
}

fn cambio() -> Cambio {
    let a = acta();
    Cambio {
        id: "C-20261205-153012-1a2b".into(), acta_id: Some("A-20261205-153012-1a2b".into()),
        proyecto: a.proyecto, fecha: a.fecha, agente: a.agente, titulo: "Resumen".into(),
        componentes: vec!["motor".into()], ubicacion: a.ubicacion,
        archivos: vec![ArchivoTocado {ruta: "src/lib.rs".into(), fuente: FuenteArchivo::Git}],
        commits: vec!["abc123".into()], verificacion: Verificacion {estado: "con_pruebas".into(),
            pruebas: vec![Prueba { que: "cargo test".into(), donde: "local".into(),
                resultado: ResultadoPrueba::Paso, evidencia: "pasó".into() }]},
        pendiente: String::new(), origen: Origen::Acta, fuentes: vec!["commit:abc123".into()],
        conversacion_no_identificada: false, conversacion_pudo_quedar_incompleta: false,
    }
}

#[test]
fn acta_filtrada_e_inmutable() {
    let (dir, b) = biblioteca();
    let mut a = acta();
    a.que_hice = "sk-ant-api03-CANARIOabcdefghijklmnopqrstuvwxyz0123456789".into();
    let guardada = b.guardar_acta(a).unwrap();
    let archivo = dir.path().join(PROYECTO).join("actas/2026/12").join(format!("{}.md", guardada.id));
    let texto = fs::read_to_string(&archivo).unwrap();
    assert!(!texto.contains("CANARIO"));
    assert!(!git(dir.path(), &["log", "-p"]).contains("CANARIO"));
    assert_eq!(guardada.secretos_eliminados, 1);
    assert_eq!(b.leer_acta(PROYECTO, &guardada.id).unwrap(), guardada);
    let mut otra = guardada;
    otra.que_hice = "Reemplazo".into();
    assert!(b.guardar_acta(otra).is_err());
    assert_eq!(fs::read_to_string(archivo).unwrap(), texto);
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), "Codex (desconocido) <agente@alejandria.local>");
    assert_eq!(git(dir.path(), &["branch", "--show-current"]), "main");
}

#[test]
fn listados_omiten_actas_y_cambios_ilegibles_sin_perder_los_validos() {
    let (dir, b) = biblioteca();
    let acta_valida = b.guardar_acta(acta()).unwrap();
    b.guardar_cambio(&cambio(), "Cuerpo correcto.", "escriba").unwrap();
    let actas = dir.path().join(PROYECTO).join("actas/2026/12");
    let cambios = dir.path().join(PROYECTO).join("cambios/2026/12");
    fs::write(actas.join("A-20261205-153012-ffff.md"), "encabezado roto").unwrap();
    fs::write(cambios.join("C-20261205-153012-ffff.md"), "encabezado roto").unwrap();

    let lista_actas = b.listar_actas(PROYECTO).unwrap();
    let lista_cambios = b.listar_cambios(PROYECTO).unwrap();
    assert_eq!(lista_actas.len(), 1);
    assert_eq!(lista_actas[0].id, acta_valida.id);
    assert_eq!(lista_cambios.len(), 1);
    assert_eq!(lista_cambios[0].0.id, cambio().id);
}

#[test]
fn index_lock_antiguo_se_limpia_al_guardar() {
    let (dir, b) = biblioteca();
    let lock = dir.path().join(".git/index.lock");
    let archivo = fs::File::create(&lock).unwrap();
    archivo
        .set_times(
            fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(11 * 60)),
        )
        .unwrap();
    drop(archivo);

    b.guardar_acta(acta()).unwrap();

    assert!(!lock.exists());
}

#[test]
fn index_lock_reciente_da_un_error_especifico() {
    let (dir, b) = biblioteca();
    let lock = dir.path().join(".git/index.lock");
    fs::write(&lock, "otro git sigue activo").unwrap();

    let error = b.guardar_acta(acta()).unwrap_err().to_string();

    assert!(error.contains(".git/index.lock"), "{error}");
    assert!(error.contains("10 minutos"), "{error}");
    assert!(lock.exists());
}


#[test]
fn ida_y_vuelta_toml() {
    let dir = TempDir::new().unwrap();
    let mut c = cambio();
    c.pendiente = "primero\n+++\n\nsegundo".into();
    let cuerpo = "Primer párrafo.\n\n+++\nOtro párrafo.\n";
    let texto = serializar(&c, cuerpo).unwrap();
    assert!(texto.starts_with("+++\n"));
    assert!(texto.ends_with(&format!("+++\n\n{cuerpo}\n")));
    assert!(texto.contains("integracion = \"solo_en_copia_de_trabajo\""));
    assert!(texto.contains("2026-12-05T15:30:12Z"));
    let ruta = dir.path().join("documento.md");
    fs::write(&ruta, texto).unwrap();
    assert_eq!(parsear::<Cambio>(&fs::read_to_string(ruta).unwrap()).unwrap(), (c, cuerpo.into()));
}

#[test]
fn id_de_cambio() {
    let (_dir, b) = biblioteca();
    assert_eq!(id_cambio_de_acta("A-20261205-153012-1a2b"), "C-20261205-153012-1a2b");
    let id = b.guardar_acta(acta()).unwrap().id;
    let sufijo = id.strip_prefix("A-20261205-153012-").unwrap();
    assert_eq!(sufijo.len(), 4);
    assert!(sufijo.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn veinte_actas_concurrentes() {
    let (dir, b) = biblioteca();
    let inicio = Arc::new(Barrier::new(20));
    let hilos: Vec<_> = (0..20).map(|_| {
        let b = b.clone();
        let inicio = inicio.clone();
        thread::spawn(move || { inicio.wait(); b.guardar_acta(acta()).unwrap().id })
    }).collect();
    let ids: HashSet<_> = hilos.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(ids.len(), 20);
    assert_eq!(b.listar_actas(PROYECTO).unwrap().len(), 20);
    let carpeta = dir.path().join(PROYECTO).join("actas/2026/12");
    assert_eq!(fs::read_dir(carpeta).unwrap().count(), 20);
    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "20");
}

#[test]
fn dos_bibliotecas_serializan_las_escrituras_en_la_misma_raiz() {
    let (dir, primera) = biblioteca();
    let segunda = Biblioteca::abrir(dir.path(), Arc::new(Filtro::nuevo())).unwrap();
    let inicio = Arc::new(Barrier::new(2));
    let hilos: Vec<_> = [primera, segunda]
        .into_iter()
        .enumerate()
        .map(|(numero, biblioteca)| {
            let inicio = inicio.clone();
            thread::spawn(move || {
                inicio.wait();
                for escritura in 0..8 {
                    let texto = format!("Ficha {numero}, revisión {escritura}");
                    biblioteca.guardar_ficha(PROYECTO, &texto, "Ada")?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .collect();
    let resultados: Vec<_> = hilos.into_iter().map(|hilo| hilo.join().unwrap()).collect();
    for resultado in resultados {
        resultado.unwrap();
    }
    assert_eq!(git(dir.path(), &["log", "--format=%H"]).lines().count(), 16);
}

#[test]
fn campo_gigante_se_recorta() {
    let (_dir, b) = biblioteca();
    let mut a = acta();
    a.que_hice = "á".repeat(50_000);
    let guardada = b.guardar_acta(a).unwrap();
    assert_eq!(guardada.que_hice, format!("{} [recortado]", "á".repeat(8000)));
}

#[test]
fn filtra_antes_de_recortar() {
    let (dir, b) = biblioteca();
    let mut a = acta();
    a.que_hice = format!("{}{CANARIO}{}", " ".repeat(7990), " ".repeat(1010 - CANARIO.len()));
    let guardada = b.guardar_acta(a).unwrap();
    assert_eq!(guardada.secretos_eliminados, 1);
    let ruta = dir.path().join(PROYECTO).join("actas/2026/12").join(format!("{}.md", guardada.id));
    let texto = fs::read_to_string(ruta).unwrap();
    assert!(!texto.contains("ghp_") && !texto.contains("CANARIO"));
    assert!(guardada.que_hice.ends_with("[recortado]"));
}

#[test]
fn filtra_cambios_y_fichas_y_respeta_el_indice_ajeno() {
    let (dir, b) = biblioteca();
    assert_eq!(b.leer_ficha(PROYECTO).unwrap(), None);
    assert!(b.listar_cambios(PROYECTO).unwrap().is_empty());
    fs::write(dir.path().join("otra.txt"), "ajeno").unwrap();
    git(dir.path(), &["add", "--", "otra.txt"]);
    let mut c = cambio();
    c.verificacion.pruebas[0].evidencia = CANARIO.into();
    b.guardar_cambio(&c, CANARIO, "local").unwrap();
    let leido = b.leer_cambio(PROYECTO, &c.id).unwrap();
    assert_eq!(leido.1, "[secreto eliminado: token_proveedor]");
    assert_eq!(leido.0.verificacion.pruebas[0].evidencia, leido.1);
    assert_eq!(b.listar_cambios(PROYECTO).unwrap(), vec![leido]);
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), "escriba (local) <escriba@alejandria.local>");
    b.guardar_ficha(PROYECTO, CANARIO, "Ada <ada@local>").unwrap();
    assert_eq!(b.leer_ficha(PROYECTO).unwrap().as_deref(), Some("[secreto eliminado: token_proveedor]"));
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), "Ada <ada@local>");
    assert!(!git(dir.path(), &["log", "-p"]).contains("CANARIO"));
    assert_eq!(git(dir.path(), &["diff", "--cached", "--name-only"]), "otra.txt");
}

#[test]
fn fallo_de_commit_revierte_el_archivo_y_permite_reintentar() {
    let (dir, b) = biblioteca();
    b.guardar_ficha(PROYECTO, "Antes", "Ada <ada@local>").unwrap();
    let bloqueo = dir.path().join(".git/HEAD.lock");
    fs::write(&bloqueo, "").unwrap();
    assert!(b.guardar_acta(acta()).is_err());
    assert!(b.listar_actas(PROYECTO).unwrap().is_empty());
    assert!(b.guardar_ficha(PROYECTO, "Después", "Ada <ada@local>").is_err());
    assert_eq!(b.leer_ficha(PROYECTO).unwrap().as_deref(), Some("Antes"));
    assert!(git(dir.path(), &["status", "--porcelain"]).is_empty());
    fs::remove_file(bloqueo).unwrap();
    b.guardar_acta(acta()).unwrap();
    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "2");
}

#[test]
fn incorpora_una_ficha_preexistente_y_la_restaura_si_falla_git() {
    let (dir, b) = biblioteca();
    let ruta = dir.path().join(PROYECTO).join("FICHA.md");
    fs::create_dir_all(ruta.parent().unwrap()).unwrap();
    fs::write(&ruta, "Borrador").unwrap();
    let bloqueo = dir.path().join(".git/HEAD.lock");
    fs::write(&bloqueo, "").unwrap();
    assert!(b.guardar_ficha(PROYECTO, "Lista", "Ada").is_err());
    assert_eq!(fs::read_to_string(&ruta).unwrap(), "Borrador");
    assert!(git(dir.path(), &["ls-files"]).is_empty());
    fs::remove_file(bloqueo).unwrap();
    b.guardar_ficha(PROYECTO, "Lista", "Ada").unwrap();
    assert_eq!(git(dir.path(), &["show", &format!("HEAD:{PROYECTO}/FICHA.md")]), "Lista");
}
