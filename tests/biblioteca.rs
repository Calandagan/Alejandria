use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::{Duration, SystemTime};
use std::thread;

use alejandria::biblioteca::Biblioteca;
use alejandria::documento::{huella, parsear, serializar};
use alejandria::modelo::*;
use alejandria::secretos::Filtro;
use chrono::{TimeZone, Utc};
use tempfile::TempDir;

const PROYECTO: &str = "Proyecto con tilde á";
const DEMO: &str = "demo";
const CANARIO: &str = "ghp_CANARIOabcdefghijklmnopqrstuvwxyz0123";
const AUTOR: &str = "reconstructor <reconstructor@alejandria.local>";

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

fn idea() -> Idea {
    let fecha = Utc.with_ymd_and_hms(2026, 12, 5, 15, 30, 12).unwrap();
    Idea {
        id: "I-0000abcd".into(), proyecto: DEMO.into(), titulo: "Cachear el índice".into(),
        estado: EstadoIdea::AMedias, componentes: vec!["motor".into()], fecha, actualizada: fecha,
        origen: Origen::Reconstruido, fuentes: vec!["conv:codex:s1#m3".into()], revisada: false,
    }
}

fn decision() -> Decision {
    let fecha = Utc.with_ymd_and_hms(2026, 12, 6, 9, 0, 0).unwrap();
    Decision {
        id: "D-0000abcd".into(), proyecto: DEMO.into(), titulo: "Usar SQLite".into(),
        estado: EstadoDecision::Vigente, componentes: vec!["indice".into()], fecha, actualizada: fecha,
        origen: Origen::Reconstruido, fuentes: vec!["commit:abc123".into()], revisada: true,
    }
}

fn pagina() -> PaginaComponente {
    PaginaComponente {
        proyecto: DEMO.into(), componente: "motor".into(),
        actualizada: Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap(),
        origen: Origen::Reconstruido, fuentes: vec!["conv:codex:s1#m3".into()],
        incorporados: vec!["C-20261206-090000-aaaa".into()],
    }
}

#[test]
fn idea_se_guarda_lee_y_lista() {
    let (dir, b) = biblioteca();
    b.guardar_idea(&idea(), "Guardar el resultado de cada consulta.", AUTOR).unwrap();

    assert!(dir.path().join("demo/ideas/I-0000abcd.md").is_file());
    assert_eq!(
        b.leer_idea(DEMO, "I-0000abcd").unwrap(),
        (idea(), "Guardar el resultado de cada consulta.".to_owned())
    );
    let ideas = b.listar_ideas(DEMO).unwrap();
    assert_eq!(ideas.len(), 1);
    assert_eq!(ideas[0].0.id, "I-0000abcd");
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), AUTOR);
    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "1");
    assert!(b.leer_idea(DEMO, "I-ffffffff").is_err());
    assert!(b.listar_ideas("otro").unwrap().is_empty());
}

#[test]
fn decision_se_guarda_lee_y_lista() {
    let (dir, b) = biblioteca();
    b.guardar_decision(&decision(), "Una sola base local.", AUTOR).unwrap();

    assert!(dir.path().join("demo/decisiones/D-0000abcd.md").is_file());
    assert_eq!(
        b.leer_decision(DEMO, "D-0000abcd").unwrap(),
        (decision(), "Una sola base local.".to_owned())
    );
    assert_eq!(b.listar_decisiones(DEMO).unwrap().len(), 1);
    assert!(b.listar_ideas(DEMO).unwrap().is_empty());
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), AUTOR);
}

#[test]
fn componente_se_guarda_lee_y_lista() {
    let (dir, b) = biblioteca();
    assert_eq!(b.leer_componente(DEMO, "motor").unwrap(), None);
    assert!(b.listar_componentes(DEMO).unwrap().is_empty());

    b.guardar_componente(&pagina(), "El motor decide los turnos.", AUTOR).unwrap();

    assert!(dir.path().join("demo/componentes/motor.md").is_file());
    assert_eq!(
        b.leer_componente(DEMO, "motor").unwrap(),
        Some((pagina(), "El motor decide los turnos.".to_owned()))
    );
    assert_eq!(b.listar_componentes(DEMO).unwrap().len(), 1);
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), AUTOR);
}

#[test]
fn pagina_de_componente_sin_incorporados_los_lee_vacios() {
    let (dir, b) = biblioteca();
    let carpeta = dir.path().join("demo").join("componentes");
    fs::create_dir_all(&carpeta).unwrap();
    // Una página guardada antes de que existiera el campo `incorporados`.
    fs::write(
        carpeta.join("motor.md"),
        "+++\nproyecto = \"demo\"\ncomponente = \"motor\"\nactualizada = \"2026-12-06T10:00:00Z\"\n\
         origen = \"reconstruido\"\nfuentes = [\"conv:codex:s1#m3\"]\n+++\n\nEl motor decide los turnos.\n",
    )
    .unwrap();

    let (leida, cuerpo) = b.leer_componente(DEMO, "motor").unwrap().unwrap();

    assert!(leida.incorporados.is_empty());
    assert_eq!(leida.fuentes, ["conv:codex:s1#m3"]);
    assert_eq!(cuerpo, "El motor decide los turnos.");
}

#[test]
fn nombre_de_componente_no_sale_de_su_carpeta() {
    let (dir, b) = biblioteca();
    for nombre in ["../fuera", "a/b", "a\\b", "a:b", "", ".git", "punto."] {
        let mut p = pagina();
        p.componente = nombre.into();
        assert!(b.guardar_componente(&p, "x", AUTOR).is_err(), "{nombre:?}");
        assert!(b.leer_componente(DEMO, nombre).is_err(), "{nombre:?}");
    }
    let mut i = idea();
    i.id = "../I-0000abcd".into();
    assert!(b.guardar_idea(&i, "x", AUTOR).is_err());
    assert!(!dir.path().join("fuera.md").exists());
    assert!(git(dir.path(), &["status", "--porcelain"]).is_empty());
}

#[test]
fn estado_idea_se_serializa_en_snake_case() {
    let texto = serializar(&idea(), "Cuerpo.").unwrap();
    assert!(texto.contains("estado = \"a_medias\""), "{texto}");
    assert_eq!(parsear::<Idea>(&texto).unwrap().0.estado, EstadoIdea::AMedias);
    for (estado, nombre) in [
        (EstadoIdea::Hecha, "hecha"), (EstadoIdea::Abandonada, "abandonada"),
        (EstadoIdea::Enterrada, "enterrada"),
    ] {
        let mut i = idea();
        i.estado = estado;
        assert!(serializar(&i, "").unwrap().contains(&format!("estado = \"{nombre}\"")));
    }
    let texto = serializar(&decision(), "Cuerpo.").unwrap();
    assert!(texto.contains("estado = \"vigente\""), "{texto}");
}

#[test]
fn idea_sin_el_campo_revisada_se_lee_como_no_revisada() {
    let (dir, b) = biblioteca();
    b.guardar_idea(&idea(), "Cuerpo.", AUTOR).unwrap();
    let ruta = dir.path().join("demo/ideas/I-0000abcd.md");
    let texto = fs::read_to_string(&ruta).unwrap().replace("revisada = false\n", "");
    assert!(!texto.contains("revisada"));
    fs::write(&ruta, texto).unwrap();

    assert!(!b.leer_idea(DEMO, "I-0000abcd").unwrap().0.revisada);
}

#[test]
fn idea_pasa_por_el_filtro() {
    let (dir, b) = biblioteca();
    let mut i = idea();
    i.titulo = format!("Probar con {CANARIO}");
    b.guardar_idea(&i, &format!("El token era {CANARIO}."), AUTOR).unwrap();

    let ruta = dir.path().join("demo/ideas/I-0000abcd.md");
    let texto = fs::read_to_string(ruta).unwrap();
    assert!(texto.contains("[secreto eliminado"), "{texto}");
    assert!(!texto.contains("CANARIO"));
    let en_git = git(dir.path(), &["show", "HEAD:demo/ideas/I-0000abcd.md"]);
    assert!(en_git.contains("[secreto eliminado") && !en_git.contains("CANARIO"));
    assert!(!git(dir.path(), &["log", "-p"]).contains("CANARIO"));
    let leida = b.leer_idea(DEMO, "I-0000abcd").unwrap();
    assert!(leida.1.contains("[secreto eliminado") && !leida.0.titulo.contains("CANARIO"));
}

#[test]
fn decision_y_componente_pasan_por_el_filtro() {
    let (dir, b) = biblioteca();
    b.guardar_decision(&decision(), &format!("Clave: {CANARIO}"), AUTOR).unwrap();
    b.guardar_componente(&pagina(), &format!("Clave: {CANARIO}"), AUTOR).unwrap();

    assert!(!git(dir.path(), &["log", "-p"]).contains("CANARIO"));
    assert!(b.leer_decision(DEMO, "D-0000abcd").unwrap().1.contains("[secreto eliminado"));
    assert!(b.leer_componente(DEMO, "motor").unwrap().unwrap().1.contains("[secreto eliminado"));
}

#[test]
fn autor_sin_correo_recibe_el_correo_de_agente() {
    let (dir, b) = biblioteca();
    b.guardar_idea(&idea(), "Cuerpo.", "reconstructor").unwrap();
    assert_eq!(
        git(dir.path(), &["log", "-1", "--format=%an <%ae>"]),
        "reconstructor <agente@alejandria.local>"
    );
}

#[test]
fn borrar_cambio_hace_commit() {
    let (dir, b) = biblioteca();
    b.guardar_cambio(&cambio(), "Cuerpo correcto.", "escriba").unwrap();
    let archivo = dir.path().join(PROYECTO).join("cambios/2026/12").join(format!("{}.md", cambio().id));
    assert!(archivo.is_file());

    b.borrar_cambio(PROYECTO, &cambio().id, AUTOR).unwrap();

    assert!(!archivo.exists());
    assert!(b.listar_cambios(PROYECTO).unwrap().is_empty());
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), AUTOR);
    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "2");
    assert!(git(dir.path(), &["status", "--porcelain"]).is_empty());
    assert!(git(dir.path(), &["ls-files"]).is_empty());
}

#[test]
fn borrar_idea_y_decision_hacen_commit() {
    let (dir, b) = biblioteca();
    b.guardar_idea(&idea(), "Una.", AUTOR).unwrap();
    b.guardar_decision(&decision(), "Otra.", AUTOR).unwrap();

    b.borrar_idea(DEMO, "I-0000abcd", "Ada <ada@local>").unwrap();

    assert!(!dir.path().join("demo/ideas/I-0000abcd.md").exists());
    assert!(b.listar_ideas(DEMO).unwrap().is_empty());
    assert_eq!(b.listar_decisiones(DEMO).unwrap().len(), 1);
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), "Ada <ada@local>");

    b.borrar_decision(DEMO, "D-0000abcd", "Ada <ada@local>").unwrap();

    assert!(b.listar_decisiones(DEMO).unwrap().is_empty());
    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "4");
    assert!(git(dir.path(), &["status", "--porcelain"]).is_empty());
}

#[test]
fn borrar_algo_que_no_existe_es_correcto_y_no_hace_commit() {
    let (dir, b) = biblioteca();
    b.guardar_idea(&idea(), "Una.", AUTOR).unwrap();

    b.borrar_idea(DEMO, "I-ffffffff", AUTOR).unwrap();
    b.borrar_decision(DEMO, "D-ffffffff", AUTOR).unwrap();
    b.borrar_cambio(DEMO, "C-20261205-153012-ffff", AUTOR).unwrap();
    b.borrar_idea("otro", "I-0000abcd", AUTOR).unwrap();

    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(b.listar_ideas(DEMO).unwrap().len(), 1);
}

#[test]
fn borrar_respeta_el_indice_ajeno_y_se_revierte_si_falla_git() {
    let (dir, b) = biblioteca();
    b.guardar_idea(&idea(), "Una.", AUTOR).unwrap();
    fs::write(dir.path().join("otra.txt"), "ajeno").unwrap();
    git(dir.path(), &["add", "--", "otra.txt"]);
    let bloqueo = dir.path().join(".git/HEAD.lock");
    fs::write(&bloqueo, "").unwrap();

    assert!(b.borrar_idea(DEMO, "I-0000abcd", AUTOR).is_err());

    assert_eq!(b.leer_idea(DEMO, "I-0000abcd").unwrap().1, "Una.");
    assert_eq!(git(dir.path(), &["diff", "--cached", "--name-only"]), "otra.txt");
    assert!(git(dir.path(), &["status", "--porcelain"]).contains("otra.txt"));
    assert!(!git(dir.path(), &["status", "--porcelain"]).contains("I-0000abcd"));
    fs::remove_file(bloqueo).unwrap();
    b.borrar_idea(DEMO, "I-0000abcd", AUTOR).unwrap();
    assert!(!dir.path().join("demo/ideas/I-0000abcd.md").exists());
    assert_eq!(git(dir.path(), &["diff", "--cached", "--name-only"]), "otra.txt");
}

#[test]
fn revision_por_defecto_es_vacia() {
    let (dir, b) = biblioteca();

    assert_eq!(b.leer_revision(DEMO).unwrap().ficha_revisada_hash, None);
    assert_eq!(b.leer_revision(DEMO).unwrap(), Revision::default());
    assert!(!dir.path().join("demo/revision.toml").exists());
}

#[test]
fn revision_se_guarda_y_se_lee() {
    let (dir, b) = biblioteca();
    let revision = Revision { ficha_revisada_hash: Some(huella("Ficha revisada")) };

    b.guardar_revision(DEMO, &revision, AUTOR).unwrap();

    assert!(dir.path().join("demo/revision.toml").is_file());
    assert_eq!(b.leer_revision(DEMO).unwrap(), revision);
    assert_eq!(git(dir.path(), &["log", "-1", "--format=%an <%ae>"]), AUTOR);
    b.guardar_revision(DEMO, &Revision::default(), AUTOR).unwrap();
    assert_eq!(b.leer_revision(DEMO).unwrap().ficha_revisada_hash, None);
    assert_eq!(git(dir.path(), &["rev-list", "--count", "HEAD"]), "2");
}

#[test]
fn huella_es_estable() {
    assert_eq!(huella("abc"), "e71fa2190541574b");
    assert_eq!(huella(""), "cbf29ce484222325");
    assert_ne!(huella("abc"), huella("abd"));
    // Los bytes UTF-8 cuentan: la huella no depende de la plataforma.
    assert_eq!(huella("ñ").len(), 16);
}
