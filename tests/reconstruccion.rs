use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use alejandria::biblioteca::Biblioteca;
use alejandria::conversaciones::{
    Conversacion, Edicion, ExtractoPrueba, Mensaje, Rol, guardar_copia,
};
use alejandria::documento::huella;
use alejandria::escriba::proveedor::{Proveedor, Respuesta};
use alejandria::escriba::{
    Escriba, FALLO_VALIDACION, LIMITE_RESPUESTA_CORRECCION, PRESUPUESTO_AGOTADO, instrucciones,
};
use alejandria::git;
use alejandria::indice::{Consulta, DocIndexado, Indice, TipoDoc, TipoTrabajo, Uso};
use alejandria::modelo::{
    Agente, ArchivoTocado, Cambio, EstadoDecision, EstadoIdea, EstadoIntegracion, FuenteArchivo,
    Idea, Origen, Prueba, ResultadoPrueba, Ubicacion, Verificacion,
};
use alejandria::proyectos::{ProyectoConfig, normalizar};
use alejandria::reconstruccion::{
    Contexto, EstadoManifiesto, EstadoReconstruccion, Estimacion, Fase, Fuente,
    FuenteNoDisponible, Hecho, Lote, Manifiesto, Plan, TOPE_LOTE_CARACTERES, TipoFuente,
    TipoHecho, aprobar, avanzar, cargar_hechos, cargar_plan, carpeta, estado_estructurado,
    estimar, estimar_caracteres, guardar_hechos, guardar_manifiesto, guardar_plan,
    hechos_en_texto, id_decision, id_idea, id_reconstruido, informe_estimacion, inventario,
    leer_manifiesto, materializar, objetivos_de_fase, partir_en_lotes, progreso,
    sobrecosto_lectura, validar_hechos, validar_pagina_componente,
};
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::servicio::herramientas::{doc_de_cambio, doc_de_idea};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Canario reutilizado de `tests/secretos.rs`.
const CANARIO_GITHUB: &str = "ghp_CANARIOabcdefghijklmnopqrstuvwxyz0123";

const PROYECTO_DEMO: &str = r#"
nombre = "Demo"
slug = "demo"

[[ubicaciones]]
ruta = "D:/demo"
tipo = "carpeta"

[[ubicaciones]]
ruta = "D:/demo2"
tipo = "carpeta"

[reconstruccion]
investigacion = ["docs/research/**"]
excluir = ["artifacts/**"]
excluir_sesiones = ["s-excluida"]
"#;

struct Entorno {
    _temporal: TempDir,
    raiz: PathBuf,
    datos: PathBuf,
    biblioteca: PathBuf,
    indice: Indice,
}

fn entorno() -> Entorno {
    let temporal = tempfile::tempdir().unwrap();
    let raiz = temporal.path().to_path_buf();
    let datos = raiz.join("datos");
    let biblioteca = datos.join("biblioteca");
    fs::create_dir_all(&biblioteca).unwrap();
    let indice = Indice::abrir(&datos.join("indice.db")).unwrap();
    Entorno {
        _temporal: temporal,
        raiz,
        datos,
        biblioteca,
        indice,
    }
}

fn proyecto(texto: &str) -> ProyectoConfig {
    toml::from_str(texto).unwrap()
}

fn documento(ruta: &str, cuerpo: String) -> DocIndexado {
    DocIndexado {
        id: format!("doc:{}", normalizar(ruta)),
        proyecto: "demo".to_owned(),
        tipo: TipoDoc::DocProyecto,
        titulo: ruta.rsplit('/').next().unwrap().to_owned(),
        cuerpo,
        ruta: ruta.to_owned(),
        fecha: "2026-01-05T00:00:00+00:00".to_owned(),
        agente: None,
    }
}

fn inicio_copias() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
}

/// Guarda en la biblioteca una copia sintética con un mensaje por texto, una hora entre cada uno.
fn copia(biblioteca: &Path, herramienta: &str, sesion: &str, textos: &[String]) {
    guardar_conversacion(biblioteca, &conversacion(herramienta, sesion, textos));
}

/// Guarda la conversación como copia del proyecto `demo` en la biblioteca.
fn guardar_conversacion(biblioteca: &Path, conversacion: &Conversacion) {
    let destino = biblioteca.join("demo").join("conversaciones");
    guardar_copia(conversacion, "demo", &Filtro::nuevo(), &destino).unwrap();
}

/// Una conversación sintética en `D:/demo`, con un mensaje por texto, una hora entre cada uno,
/// sin modelo, ediciones ni pruebas.
fn conversacion(herramienta: &str, sesion: &str, textos: &[String]) -> Conversacion {
    let inicio = inicio_copias();
    let mensajes: Vec<Mensaje> = textos
        .iter()
        .enumerate()
        .map(|(i, texto)| Mensaje {
            n: i + 1,
            rol: if i % 2 == 0 { Rol::Usuario } else { Rol::Asistente },
            fecha: inicio + Duration::hours(i as i64),
            texto: texto.clone(),
        })
        .collect();
    Conversacion {
        herramienta: herramienta.to_owned(),
        sesion: sesion.to_owned(),
        cwd: "D:/demo".to_owned(),
        rama: None,
        modelo: None,
        inicio,
        fin: inicio + Duration::hours(textos.len() as i64),
        mensajes,
        ediciones: Vec::new(),
        pruebas: Vec::new(),
        tokens: None,
        reconocidos: BTreeMap::new(),
        no_reconocidos: BTreeMap::new(),
    }
}

fn fuente(tipo: TipoFuente, clave: &str, caracteres: usize) -> Fuente {
    Fuente {
        tipo,
        clave: clave.to_owned(),
        fecha: inicio_copias(),
        caracteres,
        desde: None,
        hasta: None,
        recorte: None,
    }
}

#[test]
fn estimar_usa_caracteres_por_token() {
    assert_eq!(estimar_caracteres(35_000), (12_980, 1_870));
}

#[test]
fn partir_en_lotes_no_corta_mensajes() {
    let entorno = entorno();
    copia(&entorno.biblioteca, "codex", "s1", &vec!["x".repeat(3_000); 6]);

    let fuentes = inventario(&entorno.indice, &entorno.biblioteca, &proyecto(PROYECTO_DEMO), 10_000).unwrap();

    let rangos: Vec<_> = fuentes
        .iter()
        .map(|fuente| (fuente.tipo, fuente.clave.as_str(), fuente.desde, fuente.hasta))
        .collect();
    assert_eq!(
        rangos,
        [
            (TipoFuente::Conversacion, "conv:codex:s1", Some(1), Some(3)),
            (TipoFuente::Conversacion, "conv:codex:s1", Some(4), Some(6)),
        ]
    );
    assert_eq!(fuentes[0].fecha, inicio_copias());
    assert_eq!(fuentes[1].fecha, inicio_copias() + Duration::hours(3));

    // Aunque lleguen al revés, los lotes se arman y numeran en orden de fecha.
    let lotes = partir_en_lotes(fuentes.into_iter().rev().collect(), 10_000);

    let ids: Vec<_> = lotes.iter().map(|lote| lote.id.as_str()).collect();
    assert_eq!(ids, ["L0001", "L0002"]);
    // Un lote mide sus fuentes más el salto de línea que separa cada una de la siguiente.
    let medida = |lote: &Lote| lote.fuentes.iter().map(|f| f.caracteres).sum::<usize>() + lote.fuentes.len() - 1;
    for lote in &lotes {
        assert!(lote.caracteres <= 10_000, "{lote:?}");
        assert_eq!(lote.caracteres, medida(lote));
    }
    assert_eq!(lotes[0].fuentes[0].desde, Some(1));
    assert_eq!(lotes[1].fuentes[0].desde, Some(4));

    let juntos = partir_en_lotes(lotes.into_iter().flat_map(|lote| lote.fuentes).collect(), 20_000);
    assert_eq!(juntos.len(), 1, "{juntos:#?}");
    assert_eq!(juntos[0].caracteres, medida(&juntos[0]));
}

#[test]
fn inventario_aplica_recortes_y_exclusiones() {
    let entorno = entorno();
    let guia = "g".repeat(40_000);
    for doc in [
        // La copia de la segunda ubicación se indexa primero: igual gana la de `D:/demo`.
        documento("D:/demo2/docs/guia.md", guia.clone()),
        documento("D:/demo/docs/research/a.md", "a".repeat(5_000)),
        documento("D:/demo/docs/guia.md", guia),
        documento("D:/demo/artifacts/x.md", "x".repeat(100)),
    ] {
        entorno.indice.indexar(&doc).unwrap();
    }
    copia(&entorno.biblioteca, "codex", "s1", &["hola".to_owned(), "adiós".to_owned()]);
    copia(&entorno.biblioteca, "codex", "s-excluida", &["fuera".to_owned()]);

    let fuentes = inventario(
        &entorno.indice,
        &entorno.biblioteca,
        &proyecto(PROYECTO_DEMO),
        TOPE_LOTE_CARACTERES,
    )
    .unwrap();

    let buscar = |clave: &str| fuentes.iter().find(|fuente| fuente.clave == clave);
    let investigacion = buscar("doc:d:/demo/docs/research/a.md").expect("falta a.md");
    assert_eq!(investigacion.tipo, TipoFuente::Documento);
    // El tamaño es el del texto que se envía: el recorte más su encabezado y la marca de recorte.
    assert_eq!((investigacion.recorte, investigacion.caracteres), (Some(4_000), 4_109));
    let guia = buscar("doc:d:/demo/docs/guia.md").expect("falta guia.md");
    assert_eq!((guia.recorte, guia.caracteres), (Some(30_000), 30_104));
    assert_eq!(guia.fecha, Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap());
    assert!(buscar("doc:d:/demo/artifacts/x.md").is_none());
    assert!(buscar("doc:d:/demo2/docs/guia.md").is_none());
    assert!(buscar("conv:codex:s1").is_some());
    assert!(buscar("conv:codex:s-excluida").is_none());
    assert_eq!(fuentes.len(), 3, "{fuentes:#?}");
}

#[test]
fn inventario_deduplica_por_orden_de_ubicaciones() {
    let entorno = entorno();
    // `D:/demo2` va primero en `proyecto.toml`, aunque su ruta ordena después.
    let proyecto = proyecto(
        "nombre = \"Demo\"\nslug = \"demo\"\n\n\
         [[ubicaciones]]\nruta = \"D:/demo2\"\ntipo = \"carpeta\"\n\n\
         [[ubicaciones]]\nruta = \"D:/demo\"\ntipo = \"carpeta\"\n",
    );
    for doc in [
        documento("D:/demo/docs/guia.md", "guía repetida".to_owned()),
        documento("D:/demo2/docs/guia.md", "guía repetida".to_owned()),
        // Fuera de toda ubicación: pierde ante cualquier ubicación aunque su ruta ordene antes.
        documento("C:/fuera/copia.md", "nota repetida".to_owned()),
        documento("D:/demo/docs/nota.md", "nota repetida".to_owned()),
        documento("C:/fuera/plan.md", "p".repeat(40_000)),
    ] {
        entorno.indice.indexar(&doc).unwrap();
    }

    let fuentes = inventario(&entorno.indice, &entorno.biblioteca, &proyecto, TOPE_LOTE_CARACTERES).unwrap();

    let mut claves: Vec<_> = fuentes.iter().map(|fuente| fuente.clave.as_str()).collect();
    claves.sort();
    assert_eq!(claves, ["doc:c:/fuera/plan.md", "doc:d:/demo/docs/nota.md", "doc:d:/demo2/docs/guia.md"]);
    let plan = fuentes.iter().find(|fuente| fuente.clave == "doc:c:/fuera/plan.md").unwrap();
    assert_eq!((plan.recorte, plan.caracteres), (Some(30_000), 30_100));
}

#[test]
fn materializar_conversacion_da_referencias_de_sus_mensajes() {
    let entorno = entorno();
    copia(
        &entorno.biblioteca,
        "codex",
        "s1",
        &["mensaje-uno".to_owned(), "mensaje-dos".to_owned(), "mensaje-tres".to_owned()],
    );
    let proyecto = proyecto(PROYECTO_DEMO);
    let contexto = Contexto {
        indice: &entorno.indice,
        biblioteca: &entorno.biblioteca,
        proyecto: &proyecto,
    };
    let fuente = Fuente {
        desde: Some(2),
        hasta: Some(3),
        ..fuente(TipoFuente::Conversacion, "conv:codex:s1", 0)
    };

    let (texto, referencias) = materializar(&fuente, &contexto).unwrap();

    assert_eq!(referencias, ["conv:codex:s1#m2", "conv:codex:s1#m3"]);
    assert!(texto.contains("referencia: conv:codex:s1#m2"), "{texto}");
    assert!(texto.contains("mensaje-dos") && texto.contains("mensaje-tres"), "{texto}");
    assert!(!texto.contains("mensaje-uno"), "{texto}");
}

#[test]
fn materializar_documento_recorta_y_filtra() {
    let entorno = entorno();
    let cuerpo = format!("{CANARIO_GITHUB}\n{}", "a".repeat(5_000));
    entorno
        .indice
        .indexar(&documento("D:/demo/docs/research/a.md", cuerpo))
        .unwrap();
    let proyecto = proyecto(PROYECTO_DEMO);
    let contexto = Contexto {
        indice: &entorno.indice,
        biblioteca: &entorno.biblioteca,
        proyecto: &proyecto,
    };
    let fuente = Fuente {
        recorte: Some(4_000),
        ..fuente(TipoFuente::Documento, "doc:d:/demo/docs/research/a.md", 4_000)
    };

    let (texto, referencias) = materializar(&fuente, &contexto).unwrap();

    assert_eq!(referencias, ["doc:d:/demo/docs/research/a.md"]);
    assert!(texto.starts_with("referencia: doc:d:/demo/docs/research/a.md · documento · "), "{texto}");
    assert!(texto.contains(" [recortado a 4000 caracteres]"), "{texto}");
    assert!(texto.contains("[secreto eliminado"), "{texto}");
    assert!(!texto.contains(CANARIO_GITHUB));
}

#[test]
fn estimar_se_niega_con_plan_aprobado() {
    let entorno = entorno();
    let proyecto = proyecto(PROYECTO_DEMO);
    entorno
        .indice
        .indexar(&documento("D:/demo/docs/guia.md", "g".repeat(35_000)))
        .unwrap();
    let ahora = Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();

    let plan = estimar(&entorno.indice, &entorno.biblioteca, &proyecto, &entorno.datos, ahora).unwrap();

    assert_eq!(plan.proyecto, "demo");
    assert_eq!(plan.creado, ahora);
    assert_eq!(plan.estimacion.fuentes, 1);
    assert_eq!(plan.estimacion.caracteres, 30_104);
    // El material más el sobrecosto fijo de cada llamada: la instrucción y la lista de componentes
    // del lote de lectura, y las instrucciones de la ficha, una línea de un mes, las ideas y las
    // decisiones (el proyecto no tiene componentes).
    assert_eq!((plan.estimacion.tokens_entrada, plan.estimacion.tokens_salida), (13_230, 1_608));
    assert!(carpeta(&entorno.datos, "demo").join("plan.json").is_file());
    assert_eq!(cargar_plan(&entorno.datos, "demo").unwrap().as_ref(), Some(&plan));

    let aprobado = Plan {
        aprobado_tokens: Some(1_000),
        aprobado: Some(ahora),
        ..plan
    };
    guardar_plan(&entorno.datos, &aprobado).unwrap();

    let error = estimar(&entorno.indice, &entorno.biblioteca, &proyecto, &entorno.datos, ahora).unwrap_err();

    assert!(format!("{error:#}").contains("aprobad"), "{error:#}");
    assert_eq!(cargar_plan(&entorno.datos, "demo").unwrap(), Some(aprobado));
}

#[test]
fn cargar_plan_sin_plan_devuelve_none() {
    let entorno = entorno();
    assert_eq!(cargar_plan(&entorno.datos, "demo").unwrap(), None);
    assert_eq!(carpeta(&entorno.datos, "demo"), entorno.datos.join("reconstruccion").join("demo"));
}

#[test]
fn informe_estimacion_sigue_el_formato() {
    let plan = Plan {
        proyecto: "demo".to_owned(),
        creado: inicio_copias(),
        lotes: vec![Lote {
            id: "L0001".to_owned(),
            fuentes: vec![
                fuente(TipoFuente::Documento, "doc:a", 10),
                fuente(TipoFuente::Documento, "doc:b", 10),
                fuente(TipoFuente::Conversacion, "conv:codex:s1", 10),
                fuente(TipoFuente::Commits, "commits:D:/demo", 5),
            ],
            caracteres: 35,
        }],
        estimacion: Estimacion {
            fuentes: 4,
            lotes: 1,
            caracteres: 35,
            tokens_entrada: 120,
            tokens_salida: 30,
        },
        aprobado_tokens: None,
        aprobado: None,
        terminado: None,
    };

    assert_eq!(
        informe_estimacion(&plan),
        "Fuentes: 4 (documentos 2, conversaciones 1, commits 1)\n\
         Lotes: 1\n\
         Caracteres: 35\n\
         Tokens estimados: entrada 120, salida 30, total 150"
    );
}

/// `git` sobre un repositorio temporal, con autor y fechas fijos y sin firmar.
fn git_prueba(carpeta: &Path, argumentos: &[&str], fecha: &str) {
    let salida = Command::new("git")
        .arg("-C")
        .arg(carpeta)
        .args(["-c", "user.name=Prueba", "-c", "user.email=prueba@local"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(argumentos)
        .env("GIT_AUTHOR_DATE", fecha)
        .env("GIT_COMMITTER_DATE", fecha)
        .output()
        .unwrap();
    assert!(
        salida.status.success(),
        "git {argumentos:?}: {}",
        String::from_utf8_lossy(&salida.stderr)
    );
}

#[test]
fn commits_de_una_ubicacion_git() {
    let entorno = entorno();
    let repo = entorno.raiz.join("repo");
    fs::create_dir_all(repo.join("docs")).unwrap();
    let fecha_inicial = "2026-01-02T10:00:00+00:00";
    git_prueba(&repo, &["init", "-q", "-b", "main"], fecha_inicial);
    fs::write(repo.join("docs/a.md"), "uno").unwrap();
    git_prueba(&repo, &["add", "."], fecha_inicial);
    git_prueba(&repo, &["commit", "-q", "-m", "Primer cambio"], fecha_inicial);
    git_prueba(&repo, &["checkout", "-q", "-b", "codex/demo"], fecha_inicial);
    fs::write(repo.join("b.txt"), "dos").unwrap();
    let fecha_rama = "2026-02-03T11:00:00+00:00";
    git_prueba(&repo, &["add", "."], fecha_rama);
    git_prueba(&repo, &["commit", "-q", "-m", "Cambio en la rama\n\nCon detalle."], fecha_rama);
    git_prueba(&repo, &["checkout", "-q", "main"], fecha_rama);

    let commits = git::log(&repo).unwrap();

    assert_eq!(commits.len(), 2, "{commits:#?}");
    let primero = commits.iter().find(|c| c.mensaje.starts_with("Primer cambio")).unwrap();
    let rama = commits.iter().find(|c| c.mensaje.starts_with("Cambio en la rama")).unwrap();
    assert_eq!(primero.fecha, Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap());
    assert_eq!(primero.autor, "Prueba");
    assert_eq!(primero.archivos, ["docs/a.md"]);
    assert!(primero.decoraciones.contains("main"), "{primero:?}");
    assert!(rama.decoraciones.contains("codex/demo"), "{rama:?}");
    assert!(rama.mensaje.contains("Con detalle."), "{rama:?}");
    assert_eq!(rama.archivos, ["b.txt"]);
    assert!(git::contiene(&repo, "main", &primero.hash).unwrap());
    assert!(!git::contiene(&repo, "main", &rama.hash).unwrap());

    let ruta = repo.to_string_lossy().replace('\\', "/");
    let proyecto = proyecto(&format!(
        "nombre = \"Demo\"\nslug = \"demo\"\n\n[[ubicaciones]]\nruta = \"{ruta}\"\ntipo = \"git\"\n"
    ));
    let fuentes = inventario(&entorno.indice, &entorno.biblioteca, &proyecto, TOPE_LOTE_CARACTERES).unwrap();

    assert_eq!(fuentes.len(), 1, "{fuentes:#?}");
    assert_eq!(fuentes[0].tipo, TipoFuente::Commits);
    assert_eq!(fuentes[0].clave, format!("commits:{ruta}"));
    assert_eq!(fuentes[0].fecha, primero.fecha);
    assert!(fuentes[0].caracteres > 0);

    let contexto = Contexto {
        indice: &entorno.indice,
        biblioteca: &entorno.biblioteca,
        proyecto: &proyecto,
    };
    let (texto, referencias) = materializar(&fuentes[0], &contexto).unwrap();

    assert_eq!(
        referencias,
        [format!("commit:{}", primero.hash), format!("commit:{}", rama.hash)]
    );
    assert!(texto.contains(&format!("referencia: commit:{} · commit · ", rama.hash)), "{texto}");
    assert!(texto.contains("codex/demo"), "{texto}");
    assert!(texto.contains("Archivos: docs/a.md"), "{texto}");
}

/// Crea `demo.zip` con `tar.exe -a -cf` en `carpeta`, a partir de los archivos dados.
#[cfg(windows)]
fn crear_zip(carpeta: &Path, archivos: &[(&str, &str)]) -> PathBuf {
    for (nombre, contenido) in archivos {
        fs::write(carpeta.join(nombre), contenido).unwrap();
    }
    let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/tar.exe");
    let salida = Command::new(tar)
        .current_dir(carpeta)
        .args(["-a", "-cf", "demo.zip"])
        .args(archivos.iter().map(|(nombre, _)| *nombre))
        .output()
        .unwrap();
    assert!(salida.status.success(), "{}", String::from_utf8_lossy(&salida.stderr));
    carpeta.join("demo.zip")
}

#[cfg(windows)]
#[test]
fn zip_lista_y_lee_miembros_sin_extraer() {
    use alejandria::reconstruccion::zip;

    let temporal = tempfile::tempdir().unwrap();
    // Un nombre con tilde: tar.exe lo lista en la página de códigos del sistema.
    let archivo = crear_zip(
        temporal.path(),
        &[("notas.md", "hola"), ("decisión.md", "sí"), ("grande.txt", &"g".repeat(100))],
    );

    let miembros = zip::listar_miembros(&archivo).unwrap();

    assert_eq!(miembros, ["notas.md", "decisión.md", "grande.txt"]);
    assert_eq!(zip::leer_miembro(&archivo, "notas.md", 1_000).unwrap().as_deref(), Some("hola"));
    assert_eq!(zip::leer_miembro(&archivo, "decisión.md", 1_000).unwrap().as_deref(), Some("sí"));
    assert_eq!(zip::leer_miembro(&archivo, "grande.txt", 99).unwrap(), None);
    assert_eq!(zip::leer_miembro(&archivo, "grande.txt", 100).unwrap().map(|t| t.len()), Some(100));
    assert!(zip::leer_miembro(&archivo, "no-existe.md", 1_000).is_err());
}

/// Proyecto `demo` con una ubicación `git` por ruta, en ese orden.
fn proyecto_git(rutas: &[&Path]) -> ProyectoConfig {
    let mut texto = "nombre = \"Demo\"\nslug = \"demo\"\n".to_owned();
    for ruta in rutas {
        let ruta = ruta.to_string_lossy().replace('\\', "/");
        texto.push_str(&format!("\n[[ubicaciones]]\nruta = \"{ruta}\"\ntipo = \"git\"\n"));
    }
    proyecto(&texto)
}

/// Agrega a `repo` un commit por número, cada uno con su archivo y fechado ese día de enero.
fn commits_numerados(repo: &Path, numeros: std::ops::RangeInclusive<u32>) {
    for numero in numeros {
        let fecha = format!("2026-01-{numero:02}T10:00:00+00:00");
        fs::write(repo.join(format!("archivo-{numero}.md")), "x").unwrap();
        git_prueba(repo, &["add", "."], &fecha);
        git_prueba(repo, &["commit", "-q", "-m", &format!("Cambio número {numero}")], &fecha);
    }
}

#[test]
fn commits_se_parten_en_rangos_que_caben_en_el_tope() {
    let entorno = entorno();
    let repo = entorno.raiz.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_prueba(&repo, &["init", "-q", "-b", "main"], "2026-01-01T10:00:00+00:00");
    commits_numerados(&repo, 1..=6);
    let commits = git::log(&repo).unwrap();
    assert_eq!(commits.len(), 6);
    let proyecto = proyecto_git(&[&repo]);
    let contexto = Contexto {
        indice: &entorno.indice,
        biblioteca: &entorno.biblioteca,
        proyecto: &proyecto,
    };
    // Cada bloque de commit ronda los 160 caracteres: caben dos por rango, nunca los seis.
    let tope = 400;

    let fuentes = inventario(&entorno.indice, &entorno.biblioteca, &proyecto, tope).unwrap();

    assert!(fuentes.len() >= 2, "{fuentes:#?}");
    let mut siguiente = 1;
    for fuente in &fuentes {
        assert_eq!(fuente.tipo, TipoFuente::Commits);
        assert_eq!(fuente.clave, format!("commits:{}", repo.to_string_lossy().replace('\\', "/")));
        let (desde, hasta) = (fuente.desde.unwrap(), fuente.hasta.unwrap());
        assert_eq!(desde, siguiente, "{fuentes:#?}");
        assert!(desde <= hasta, "{fuente:?}");
        assert!(fuente.caracteres <= tope, "{fuente:?}");
        assert_eq!(fuente.fecha, commits[desde - 1].fecha);

        let (texto, referencias) = materializar(fuente, &contexto).unwrap();

        let esperadas: Vec<String> = commits[desde - 1..hasta]
            .iter()
            .map(|commit| format!("commit:{}", commit.hash))
            .collect();
        assert_eq!(referencias, esperadas);
        assert_eq!(texto.chars().count(), fuente.caracteres, "{texto}");
        siguiente = hasta + 1;
    }
    assert_eq!(siguiente, commits.len() + 1, "{fuentes:#?}");
}

#[test]
fn commits_de_worktrees_del_mismo_repo_salen_una_vez() {
    let entorno = entorno();
    let repo = entorno.raiz.join("repo");
    let worktree = entorno.raiz.join("worktree");
    fs::create_dir_all(&repo).unwrap();
    git_prueba(&repo, &["init", "-q", "-b", "main"], "2026-01-01T10:00:00+00:00");
    commits_numerados(&repo, 1..=1);
    let destino = worktree.to_string_lossy().replace('\\', "/");
    git_prueba(&repo, &["worktree", "add", "-q", "-b", "rama-wt", &destino], "2026-01-02T10:00:00+00:00");
    commits_numerados(&worktree, 2..=2);
    let proyecto = proyecto_git(&[&repo, &worktree]);
    let contexto = Contexto {
        indice: &entorno.indice,
        biblioteca: &entorno.biblioteca,
        proyecto: &proyecto,
    };

    let fuentes = inventario(&entorno.indice, &entorno.biblioteca, &proyecto, TOPE_LOTE_CARACTERES).unwrap();

    // La historia es una sola: sale una vez, bajo la primera ubicación de `proyecto.toml`.
    let claves: Vec<_> = fuentes.iter().map(|fuente| fuente.clave.clone()).collect();
    assert_eq!(claves, [format!("commits:{}", repo.to_string_lossy().replace('\\', "/"))]);
    let (_, referencias) = materializar(&fuentes[0], &contexto).unwrap();
    assert_eq!(referencias.len(), 2, "{referencias:?}");
}

// ---------------------------------------------------------------------------------------------
// Pasada de lectura, aprobación, presupuesto y fases
// ---------------------------------------------------------------------------------------------

/// Proveedor de guion: devuelve respuestas fijas, cada una con los tokens de entrada que
/// reporta, y anota cada prompt que recibe.
struct Guion {
    respuestas: Mutex<VecDeque<(String, u64)>>,
    recibido: Mutex<Vec<String>>,
}

impl Guion {
    fn nuevo(respuestas: Vec<(String, u64)>) -> Arc<Guion> {
        Arc::new(Guion {
            respuestas: Mutex::new(respuestas.into()),
            recibido: Mutex::new(Vec::new()),
        })
    }

    fn recibido(&self) -> Vec<String> {
        self.recibido.lock().unwrap().clone()
    }

    /// Agrega respuestas al final del guion, cada una con los tokens de entrada que reporta.
    fn agregar(&self, respuestas: impl IntoIterator<Item = (String, u64)>) {
        self.respuestas.lock().unwrap().extend(respuestas);
    }
}

impl Proveedor for Guion {
    fn nombre(&self) -> String {
        "guion".to_owned()
    }

    fn completar(&self, instrucciones: &str) -> anyhow::Result<Respuesta> {
        self.recibido.lock().unwrap().push(instrucciones.to_owned());
        let (texto, tokens) = self
            .respuestas
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("el guion no tiene más respuestas"))?;
        Ok(Respuesta {
            texto,
            uso: Uso {
                tokens_entrada: tokens,
                tokens_salida: 0,
                costo_usd: None,
            },
        })
    }
}

/// Proveedor que tarda `retardo` en responder y anota cuánto tardó cada llamada y cuántas
/// había a la vez. Responde a la lectura citando la primera referencia del material.
struct ProveedorLento {
    retardo: std::time::Duration,
    en_curso: Mutex<i32>,
    maximo: Mutex<i32>,
    intervalos: Mutex<Vec<(std::time::Instant, std::time::Instant)>>,
}

impl ProveedorLento {
    fn nuevo(retardo: std::time::Duration) -> Arc<ProveedorLento> {
        Arc::new(ProveedorLento {
            retardo,
            en_curso: Mutex::new(0),
            maximo: Mutex::new(0),
            intervalos: Mutex::new(Vec::new()),
        })
    }

    fn maximo(&self) -> i32 {
        *self.maximo.lock().unwrap()
    }

    fn intervalos(&self) -> Vec<(std::time::Instant, std::time::Instant)> {
        self.intervalos.lock().unwrap().clone()
    }
}

impl Proveedor for ProveedorLento {
    fn nombre(&self) -> String {
        "lento".to_owned()
    }

    fn completar(&self, instrucciones: &str) -> anyhow::Result<Respuesta> {
        {
            let mut en_curso = self.en_curso.lock().unwrap();
            *en_curso += 1;
            let mut maximo = self.maximo.lock().unwrap();
            *maximo = (*maximo).max(*en_curso);
        }
        let inicio = std::time::Instant::now();
        std::thread::sleep(self.retardo);
        let fin = std::time::Instant::now();
        *self.en_curso.lock().unwrap() -= 1;
        self.intervalos.lock().unwrap().push((inicio, fin));
        let material = instrucciones
            .split_once("Material del lote:\n")
            .map_or(instrucciones, |(_, material)| material);
        let digito = material
            .split("conv:codex:s1#m")
            .nth(1)
            .and_then(|resto| resto.chars().next())
            .ok_or_else(|| anyhow::anyhow!("el material no trae referencias de la conversación"))?;
        Ok(Respuesta {
            texto: respuesta_citando(&format!("conv:codex:s1#m{digito}")),
            uso: Uso {
                tokens_entrada: 10,
                tokens_salida: 0,
                costo_usd: None,
            },
        })
    }
}

const PROYECTO_COMPONENTES: &str = r#"
nombre = "Demo"
slug = "demo"
componentes = ["motor", "interfaz", "sin-hechos"]
"#;

struct Taller {
    _temporal: TempDir,
    datos: PathBuf,
    escriba: Escriba,
    proveedor: Arc<Guion>,
    proyecto: ProyectoConfig,
}

/// Un escriba con biblioteca e índice temporales, la copia `conv:codex:s1` de 3 mensajes y un
/// plan sin aprobar con un lote por rango de mensajes (`L0001`, `L0002`, …).
fn taller(rangos: &[(usize, usize)], respuestas: Vec<(String, u64)>) -> Taller {
    taller_con_proyecto(PROYECTO_COMPONENTES, rangos, respuestas)
}

/// Como `taller`, con el `proyecto.toml` que se indique.
fn taller_con_proyecto(
    texto_proyecto: &str,
    rangos: &[(usize, usize)],
    respuestas: Vec<(String, u64)>,
) -> Taller {
    let temporal = tempfile::tempdir().unwrap();
    let datos = temporal.path().join("datos");
    let biblioteca = Biblioteca::abrir(&datos.join("biblioteca"), Arc::new(Filtro::nuevo())).unwrap();
    copia(
        biblioteca.raiz(),
        "codex",
        "s1",
        &["mensaje-uno".to_owned(), "mensaje-dos".to_owned(), "mensaje-tres".to_owned()],
    );
    let lotes: Vec<Lote> = rangos
        .iter()
        .enumerate()
        .map(|(i, &(desde, hasta))| Lote {
            id: format!("L{:04}", i + 1),
            fuentes: vec![Fuente {
                desde: Some(desde),
                hasta: Some(hasta),
                ..fuente(TipoFuente::Conversacion, "conv:codex:s1", 100)
            }],
            caracteres: 100,
        })
        .collect();
    let plan = Plan {
        proyecto: "demo".to_owned(),
        creado: inicio_copias(),
        estimacion: Estimacion {
            fuentes: lotes.len(),
            lotes: lotes.len(),
            caracteres: 100 * lotes.len(),
            tokens_entrada: 0,
            tokens_salida: 0,
        },
        lotes,
        aprobado_tokens: None,
        aprobado: None,
        terminado: None,
    };
    guardar_plan(&datos, &plan).unwrap();
    let proyecto = proyecto(texto_proyecto);
    let proveedor = Guion::nuevo(respuestas);
    let escriba = Escriba {
        biblioteca,
        indice: Indice::abrir(&datos.join("indice.db")).unwrap(),
        proyectos: vec![proyecto.clone()],
        proveedor: proveedor.clone(),
        tope_tokens_diario: 100_000_000,
        trabajos_simultaneos: 1,
        avance: Mutex::new(()),
        exclusiones: Exclusiones::desde(&[], temporal.path()).unwrap(),
        datos: datos.clone(),
        idioma: alejandria::config::Idioma::Es,
    };
    Taller {
        _temporal: temporal,
        datos,
        escriba,
        proveedor,
        proyecto,
    }
}

fn ruta_hechos(datos: &Path, lote: &str) -> PathBuf {
    carpeta(datos, "demo").join("hechos").join(format!("{lote}.json"))
}

/// Respuesta de lectura con un solo hecho `cambio` del motor que cita `referencia`.
fn respuesta_citando(referencia: &str) -> String {
    json!({"hechos": [{
        "fecha": "2026-01-01",
        "tipo": "cambio",
        "titulo": "Motor nuevo",
        "texto": format!("Se agregó el motor [fuente: {referencia}]."),
        "componentes": ["motor"],
        "estado_idea": null,
        "estado_decision": null
    }]})
    .to_string()
}

/// Respuesta de lectura con un solo hecho, sin bloque de código.
fn respuesta_con(hecho: Value) -> String {
    json!({ "hechos": [hecho] }).to_string()
}

#[test]
fn lectura_rechaza_referencias_fuera_del_lote() {
    let taller = taller(
        &[(1, 3)],
        vec![
            (respuesta_citando("conv:codex:otra#m1"), 10),
            (respuesta_citando("conv:codex:s1#m2"), 10),
        ],
    );
    let encolados =
        aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap();
    assert_eq!(encolados, 1);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    assert!(recibido[0].starts_with(instrucciones::LECTURA), "{}", recibido[0]);
    // Las líneas del material son `referencia: <ref> · <clase> · <fecha>`: el modelo debe citar
    // solo el identificador, o la cita no pasa la validación y gasta una corrección.
    assert!(
        instrucciones::LECTURA.contains("copia el identificador que sigue a «referencia:», sin lo que va después de «·»"),
        "{}",
        instrucciones::LECTURA
    );
    assert!(recibido[0].contains("\"motor\"") && recibido[0].contains("\"sin-hechos\""), "{}", recibido[0]);
    assert!(recibido[0].contains("referencia: conv:codex:s1#m1 · conversación"), "{}", recibido[0]);
    assert!(recibido[0].contains("mensaje-uno") && recibido[0].contains("mensaje-tres"), "{}", recibido[0]);
    assert!(error_de_correccion(&recibido[1]).contains("conv:codex:otra#m1"), "{}", recibido[1]);
    assert!(ruta_hechos(&taller.datos, "L0001").is_file());
    let hechos = cargar_hechos(&taller.datos, "demo").unwrap();
    assert_eq!(hechos.len(), 1, "{hechos:#?}");
    assert_eq!(hechos[0].lote, "L0001");
    assert_eq!(hechos[0].fuentes, ["conv:codex:s1#m2"]);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());

    // Si las dos respuestas de cada intento son inválidas, el trabajo se reintenta una sola vez y
    // queda en error, sin archivo de hechos: cuatro llamadas en total.
    let taller = self::taller(&[(1, 3)], vec![(respuesta_citando("conv:codex:otra#m1"), 10); 12]);
    aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap();

    for dia in 1..=2 {
        assert!(taller.escriba.procesar_siguiente(Utc::now() + Duration::days(dia)).unwrap());
    }

    let errores = taller.escriba.indice.trabajos_con_error(Some("demo")).unwrap();
    assert_eq!(errores.len(), 1, "{errores:#?}");
    assert_eq!(errores[0].0.tipo, TipoTrabajo::ReconstruirLectura);
    assert_eq!(errores[0].0.objetivo, "L0001");
    assert_eq!(errores[0].0.intentos, 2);
    assert!(errores[0].1.contains("no pasó la validación"), "{}", errores[0].1);
    assert!(!ruta_hechos(&taller.datos, "L0001").exists());
    assert!(cargar_hechos(&taller.datos, "demo").unwrap().is_empty());
    assert_eq!(taller.proveedor.recibido().len(), 4);
}

#[test]
fn lectura_exige_estado_de_idea() {
    let refs = HashSet::from(["conv:codex:s1#m1".to_owned()]);
    let componentes = ["motor".to_owned()];
    let con_estados = |tipo: &str, estado_idea: Value, estado_decision: Value| {
        respuesta_con(json!({
            "fecha": "2026-01-01",
            "tipo": tipo,
            "titulo": "Caché de lotes",
            "texto": "Se propuso una caché de lotes [fuente: conv:codex:s1#m1].",
            "componentes": [],
            "estado_idea": estado_idea,
            "estado_decision": estado_decision
        }))
    };

    let error = validar_hechos(&con_estados("idea", Value::Null, Value::Null), &refs, &componentes, "L0001")
        .unwrap_err();
    assert!(format!("{error:#}").contains("estado_idea"), "{error:#}");
    let error = validar_hechos(&con_estados("decision", Value::Null, Value::Null), &refs, &componentes, "L0001")
        .unwrap_err();
    assert!(format!("{error:#}").contains("estado_decision"), "{error:#}");

    let hechos =
        validar_hechos(&con_estados("idea", json!("a_medias"), Value::Null), &refs, &componentes, "L0001")
            .unwrap();
    assert_eq!(hechos[0].tipo, TipoHecho::Idea);
    assert_eq!(hechos[0].estado_idea, Some(EstadoIdea::AMedias));
    let hechos =
        validar_hechos(&con_estados("decision", Value::Null, json!("descartada")), &refs, &componentes, "L0001")
            .unwrap();
    assert_eq!(hechos[0].estado_decision, Some(EstadoDecision::Descartada));
}

#[test]
fn lectura_deriva_fuentes_de_las_citas() {
    let refs: HashSet<String> = (1..=3).map(|n| format!("conv:codex:s1#m{n}")).collect();
    let componentes = ["motor".to_owned()];
    let decision = json!({
        "fecha": "2026-01-02",
        "tipo": "decision",
        "titulo": "Lotes en orden de fecha",
        "texto": "Se decidió ordenar los lotes por fecha [fuente: conv:codex:s1#m3].\n\n\
                  La revisión lo confirmó [fuente: conv:codex:s1#m1].",
        "componentes": ["motor"],
        "estado_idea": null,
        "estado_decision": "vigente"
    });
    // Con la misma tolerancia que las actas: la respuesta puede venir en un bloque de código.
    let respuesta = format!("```json\n{}\n```", respuesta_con(decision));

    let hechos = validar_hechos(&respuesta, &refs, &componentes, "L0002").unwrap();

    assert_eq!(hechos.len(), 1, "{hechos:#?}");
    assert_eq!(hechos[0].fuentes, ["conv:codex:s1#m1", "conv:codex:s1#m3"]);
    assert_eq!(hechos[0].lote, "L0002");
    assert_eq!(hechos[0].fecha, NaiveDate::from_ymd_opt(2026, 1, 2).unwrap());
    assert_eq!(hechos[0].componentes, ["motor"]);

    // Un hecho que no cita nada del lote no pasa, aunque se marque como deducción.
    let deduccion = respuesta_con(json!({
        "fecha": "2026-01-02",
        "tipo": "estado",
        "titulo": "Motor estable",
        "texto": "El motor parece estable (deducción).",
        "componentes": [],
        "estado_idea": null,
        "estado_decision": null
    }));
    let error = validar_hechos(&deduccion, &refs, &componentes, "L0002").unwrap_err();
    assert!(format!("{error:#}").contains("no cita"), "{error:#}");
}

#[test]
fn lectura_pide_ideas_de_planes_no_implementados_y_citas_exactas() {
    let instruccion = instrucciones::LECTURA;
    for fragmento in [
        "plan, diseño, propuesta o mejora",
        "no implementado, pendiente, a medias, descartado o abandonado",
        "genera además un hecho de tipo idea",
        "aunque el mismo tema también genere hechos estado o decision",
        "apunta al mensaje o documento exacto",
        "cita todos esos mensajes",
    ] {
        assert!(instruccion.contains(fragmento), "falta «{fragmento}» en: {instruccion}");
    }
}

#[test]
fn lectura_nombra_los_componentes_que_no_estan_en_la_lista() {
    let refs = HashSet::from(["conv:codex:s1#m1".to_owned()]);
    let componentes = ["motor".to_owned(), "interfaz".to_owned()];
    let respuesta = respuesta_con(json!({
        "fecha": "2026-01-02",
        "tipo": "cambio",
        "titulo": "Cargador nuevo",
        "texto": "Se agregó un cargador [fuente: conv:codex:s1#m1].",
        "componentes": ["motor", "cargador"],
        "estado_idea": null,
        "estado_decision": null
    }));

    let error = validar_hechos(&respuesta, &refs, &componentes, "L0001").unwrap_err();

    let texto = format!("{error:#}");
    assert!(texto.contains("cargador"), "{texto}");
    assert!(texto.contains("motor") && texto.contains("interfaz"), "{texto}");
}

#[test]
fn presupuesto_agotado_detiene_y_reanuda() {
    let taller = taller(
        &[(1, 2), (3, 3)],
        vec![
            (respuesta_citando("conv:codex:s1#m1"), 150),
            (respuesta_citando("conv:codex:s1#m3"), 10),
        ],
    );
    let indice = &taller.escriba.indice;
    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 100, Utc::now()).unwrap(), 2);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 1);
    assert!(ruta_hechos(&taller.datos, "L0001").is_file());
    assert!(!ruta_hechos(&taller.datos, "L0002").exists());
    let errores = indice.trabajos_con_error(Some("demo")).unwrap();
    assert_eq!(errores.len(), 1, "{errores:#?}");
    assert_eq!(errores[0].0.objetivo, "L0002");
    assert_eq!(errores[0].1, PRESUPUESTO_AGOTADO);
    assert_eq!(
        progreso(indice, &taller.datos, "demo").unwrap().as_deref(),
        Some("Reconstrucción demo: lectura 1/2 lotes, armado 0/0 objetivos, tokens 150 de 100")
    );
    // Sin una aprobación nueva, el trabajo no vuelve a la cola.
    assert!(!taller.escriba.procesar_siguiente(Utc::now() + Duration::days(1)).unwrap());

    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap(), 1);
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 2);
    assert!(ruta_hechos(&taller.datos, "L0002").is_file());
    assert!(indice.trabajos_con_error(Some("demo")).unwrap().is_empty());
    // Al terminar la lectura, el escriba avanza solo a la fase de componentes.
    assert_eq!(
        progreso(indice, &taller.datos, "demo").unwrap().as_deref(),
        Some("Reconstrucción demo: lectura 2/2 lotes, armado 0/1 objetivos, tokens 160 de 1000000")
    );
}

/// Proveedor que falla con el error de presupuesto envuelto en un contexto, como llegaría si
/// alguna capa entre el chequeo y el trabajador le agregara `.context(…)`.
struct PresupuestoConContexto;

impl Proveedor for PresupuestoConContexto {
    fn nombre(&self) -> String {
        "con contexto".to_owned()
    }

    fn completar(&self, _instrucciones: &str) -> anyhow::Result<Respuesta> {
        Err(anyhow::anyhow!(PRESUPUESTO_AGOTADO).context("armar componente:motor"))
    }
}

#[test]
fn presupuesto_agotado_se_reconoce_aunque_tenga_contexto() {
    let mut taller = taller(&[(1, 3)], Vec::new());
    taller.escriba.proveedor = Arc::new(PresupuestoConContexto);
    let indice = &taller.escriba.indice;
    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 1_000, Utc::now()).unwrap(), 1);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    // Queda en error, sin reintento y con el texto exacto de la constante...
    let errores = indice.trabajos_con_error(Some("demo")).unwrap();
    assert_eq!(errores.len(), 1, "{errores:#?}");
    assert_eq!(errores[0].1, PRESUPUESTO_AGOTADO);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);
    // ...para que una aprobación nueva lo reabra.
    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 2_000, Utc::now()).unwrap(), 1);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 1);
}

#[test]
fn sin_aprobacion_no_hay_trabajos() {
    let taller = taller(&[(1, 3)], Vec::new());

    assert_eq!(avanzar(&taller.escriba.indice, &taller.proyecto, &taller.datos).unwrap(), 0);

    assert_eq!(taller.escriba.indice.trabajos_pendientes().unwrap(), 0);
    assert_eq!(progreso(&taller.escriba.indice, &taller.datos, "demo").unwrap(), None);

    // Sin plan tampoco.
    let otro = entorno();
    assert_eq!(avanzar(&otro.indice, &proyecto(PROYECTO_DEMO), &otro.datos).unwrap(), 0);
    assert_eq!(otro.indice.trabajos_pendientes().unwrap(), 0);
}

#[test]
fn aprobar_dos_veces_no_duplica_trabajos() {
    let taller = taller(&[(1, 2), (3, 3)], Vec::new());
    let indice = &taller.escriba.indice;
    let primera = Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();

    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 1_000, primera).unwrap(), 2);
    assert_eq!(
        aprobar(indice, &taller.proyecto, &taller.datos, 2_000, primera + Duration::hours(1)).unwrap(),
        0
    );

    assert_eq!(indice.trabajos_pendientes().unwrap(), 2);
    let plan = cargar_plan(&taller.datos, "demo").unwrap().unwrap();
    assert_eq!(plan.aprobado_tokens, Some(2_000));
    assert_eq!(plan.aprobado, Some(primera));
}

/// Deja el lote `L0001` leído en el disco y su trabajo terminado, sin avanzar la fase.
fn lote_leido_sin_avanzar(taller: &Taller) -> alejandria::indice::Trabajo {
    let indice = &taller.escriba.indice;
    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap(), 1);
    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(trabajo.objetivo, "L0001");
    guardar_hechos(
        &taller.datos,
        "demo",
        "L0001",
        &[hecho(TipoHecho::Cambio, "2026-01-01", "Motor nuevo", &["motor"])],
    )
    .unwrap();
    trabajo
}

#[test]
fn avanzar_no_cierra_la_fase_mientras_queda_un_trabajo_en_curso() {
    let taller = taller(&[(1, 1)], Vec::new());
    let indice = &taller.escriba.indice;
    let trabajo = lote_leido_sin_avanzar(&taller);

    // Aunque el lote ya tiene sus hechos, su trabajo sigue en curso: la fase no se cierra y no
    // se encola el armado.
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 0);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);

    indice
        .terminar_trabajo(trabajo.id, &Uso {
            tokens_entrada: 0,
            tokens_salida: 0,
            costo_usd: None,
        })
        .unwrap();
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 1);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 1);
}

#[test]
fn avanzar_a_la_vez_encola_la_siguiente_fase_una_sola_vez() {
    let taller = taller(&[(1, 1)], Vec::new());
    let indice = &taller.escriba.indice;
    let trabajo = lote_leido_sin_avanzar(&taller);
    indice
        .terminar_trabajo(trabajo.id, &Uso {
            tokens_entrada: 0,
            tokens_salida: 0,
            costo_usd: None,
        })
        .unwrap();

    // Como si hubieran terminado dos trabajos a la vez: entre los dos avances solo se encola
    // una vez el objetivo de la fase siguiente.
    let resultados: Vec<usize> = std::thread::scope(|hilos| {
        let primero = hilos.spawn(|| taller.escriba.avanzar_reconstrucciones().unwrap());
        let segundo = taller.escriba.avanzar_reconstrucciones().unwrap();
        vec![primero.join().unwrap(), segundo]
    });
    assert_eq!(resultados.iter().sum::<usize>(), 1, "{resultados:?}");
    assert_eq!(indice.trabajos_pendientes().unwrap(), 1);
}

/// Espera a que los lotes dados tengan sus hechos guardados, con un plazo amplio.
fn esperar_lotes(datos: &Path, lotes: &[&str]) {
    let inicio = std::time::Instant::now();
    while !lotes.iter().all(|lote| ruta_hechos(datos, lote).is_file()) {
        assert!(
            inicio.elapsed() < std::time::Duration::from_secs(30),
            "los lotes {lotes:?} no se leyeron"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn tres_lotes_se_procesan_a_la_vez_con_tres_trabajadores() {
    let mut taller = taller(&[(1, 1), (2, 2), (3, 3)], Vec::new());
    let lento = ProveedorLento::nuevo(std::time::Duration::from_millis(1_200));
    taller.escriba.proveedor = lento.clone();
    taller.escriba.trabajos_simultaneos = 3;
    let datos = taller.datos.clone();
    assert_eq!(
        aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap(),
        3
    );
    let escriba = Arc::new(taller.escriba);

    let inicio = std::time::Instant::now();
    Arc::clone(&escriba).correr();
    esperar_lotes(&datos, &["L0001", "L0002", "L0003"]);
    let tardado = inicio.elapsed();

    let intervalos = lento.intervalos();
    assert_eq!(intervalos.len(), 3, "{intervalos:?}");
    assert!(lento.maximo() >= 2, "máximo de llamadas a la vez: {}", lento.maximo());
    let inicio_comun = intervalos.iter().map(|(inicio, _)| *inicio).max().unwrap();
    let fin_comun = intervalos.iter().map(|(_, fin)| *fin).min().unwrap();
    assert!(inicio_comun < fin_comun, "los intervalos no se solapan: {intervalos:?}");
    // En serie, tres llamadas de 1200 ms pasarían de 3600 ms, más dos esperas de 5 s entre
    // turnos del único trabajador. El margen es amplio a propósito: con la suite entera
    // corriendo a la vez, los hilos se reparten la máquina y todo tarda más.
    assert!(
        tardado < std::time::Duration::from_millis(6_000),
        "tardó {tardado:?} en leer tres lotes"
    );
}

#[test]
fn con_un_trabajador_los_lotes_no_se_solapan() {
    let mut taller = taller(&[(1, 1), (2, 2)], Vec::new());
    let lento = ProveedorLento::nuevo(std::time::Duration::from_millis(600));
    taller.escriba.proveedor = lento.clone();
    taller.escriba.trabajos_simultaneos = 1;
    let datos = taller.datos.clone();
    assert_eq!(
        aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap(),
        2
    );
    let escriba = Arc::new(taller.escriba);

    Arc::clone(&escriba).correr();
    esperar_lotes(&datos, &["L0001", "L0002"]);

    assert_eq!(lento.maximo(), 1);
    let intervalos = lento.intervalos();
    assert_eq!(intervalos.len(), 2, "{intervalos:?}");
    assert!(
        intervalos[0].1 <= intervalos[1].0,
        "con un trabajador las llamadas no deben solaparse: {intervalos:?}"
    );
}

fn hecho(tipo: TipoHecho, fecha: &str, titulo: &str, componentes: &[&str]) -> Hecho {
    Hecho {
        lote: "L0001".to_owned(),
        fecha: fecha.parse().unwrap(),
        tipo,
        titulo: titulo.to_owned(),
        texto: format!("{titulo} [fuente: conv:codex:s1#m1]."),
        componentes: componentes.iter().map(|componente| componente.to_string()).collect(),
        estado_idea: (tipo == TipoHecho::Idea).then_some(EstadoIdea::AMedias),
        estado_decision: (tipo == TipoHecho::Decision).then_some(EstadoDecision::Vigente),
        fuentes: vec!["conv:codex:s1#m1".to_owned()],
    }
}

/// Toma de la cola todos los trabajos elegibles y devuelve sus objetivos, en el orden en que
/// salen. Todos deben ser de armado.
fn tomar_objetivos(indice: &Indice) -> Vec<String> {
    tomar_trabajos(indice).into_iter().map(|trabajo| trabajo.objetivo).collect()
}

fn tomar_trabajos(indice: &Indice) -> Vec<alejandria::indice::Trabajo> {
    let mut tomados = Vec::new();
    while let Some(trabajo) = indice.tomar_trabajo(Utc::now()).unwrap() {
        assert_eq!(trabajo.tipo, TipoTrabajo::ReconstruirArmado, "{trabajo:?}");
        tomados.push(trabajo);
    }
    tomados
}

fn terminar_trabajos(indice: &Indice, trabajos: &[alejandria::indice::Trabajo]) {
    let sin_uso = Uso { tokens_entrada: 0, tokens_salida: 0, costo_usd: None };
    for trabajo in trabajos {
        indice.terminar_trabajo(trabajo.id, &sin_uso).unwrap();
    }
}

fn marcar(datos: &Path, objetivos: &[String], estado: EstadoManifiesto) {
    for objetivo in objetivos {
        let manifiesto = Manifiesto {
            objetivo: objetivo.clone(),
            estado,
            escritos: Vec::new(),
        };
        guardar_manifiesto(datos, "demo", &manifiesto).unwrap();
        assert_eq!(leer_manifiesto(datos, "demo", objetivo).unwrap(), Some(manifiesto));
    }
}

#[test]
fn avanzar_sigue_las_fases_en_orden() {
    let taller = taller(&[(1, 3)], Vec::new());
    let (indice, proyecto, datos) = (&taller.escriba.indice, &taller.proyecto, &taller.datos);
    let hechos = vec![
        hecho(TipoHecho::Cambio, "2026-02-03", "Ajuste general", &[]),
        hecho(TipoHecho::Cambio, "2026-01-10", "Motor nuevo", &["motor"]),
        hecho(TipoHecho::Estado, "2026-01-12", "Interfaz estable", &["interfaz"]),
        hecho(TipoHecho::Idea, "2026-01-15", "Caché del motor", &["motor"]),
        hecho(TipoHecho::Decision, "2026-01-20", "Lotes por fecha", &[]),
    ];
    guardar_hechos(datos, "demo", "L0001", &hechos).unwrap();
    let mut plan = cargar_plan(datos, "demo").unwrap().unwrap();
    plan.aprobado_tokens = Some(1_000);
    plan.aprobado = Some(Utc::now());
    guardar_plan(datos, &plan).unwrap();

    let cargados = cargar_hechos(datos, "demo").unwrap();
    let fechas: Vec<String> = cargados.iter().map(|hecho| hecho.fecha.to_string()).collect();
    assert_eq!(fechas, ["2026-01-10", "2026-01-12", "2026-01-15", "2026-01-20", "2026-02-03"]);
    let reparto: Vec<(String, Vec<&str>)> = objetivos_de_fase(Fase::Componentes, &cargados, proyecto)
        .into_iter()
        .map(|(objetivo, suyos)| (objetivo, suyos.iter().map(|hecho| hecho.titulo.as_str()).collect()))
        .collect();
    assert_eq!(
        reparto,
        [
            ("componente:motor".to_owned(), vec!["Motor nuevo", "Caché del motor"]),
            ("componente:interfaz".to_owned(), vec!["Interfaz estable"]),
        ]
    );

    // Componentes: solo los que tienen hechos.
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 2);
    let trabajos_comp = tomar_trabajos(indice);
    let componentes: Vec<String> = trabajos_comp.iter().map(|t| t.objetivo.clone()).collect();
    assert_eq!(componentes, ["componente:motor", "componente:interfaz"]);
    // Un manifiesto en progreso no cierra la fase.
    marcar(datos, &componentes[..1], EstadoManifiesto::EnProgreso);
    marcar(datos, &componentes[1..], EstadoManifiesto::Hecho);
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 0);
    assert!(tomar_objetivos(indice).is_empty());

    marcar(datos, &componentes, EstadoManifiesto::Hecho);
    terminar_trabajos(indice, &trabajos_comp);
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 1);
    let trabajos_ficha = tomar_trabajos(indice);
    let ficha: Vec<String> = trabajos_ficha.iter().map(|t| t.objetivo.clone()).collect();
    assert_eq!(ficha, ["ficha"]);

    marcar(datos, &ficha, EstadoManifiesto::Hecho);
    terminar_trabajos(indice, &trabajos_ficha);
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 2);
    let trabajos_lineas = tomar_trabajos(indice);
    let lineas: Vec<String> = trabajos_lineas.iter().map(|t| t.objetivo.clone()).collect();
    assert_eq!(lineas, ["linea:2026-01", "linea:2026-02"]);

    marcar(datos, &lineas, EstadoManifiesto::Hecho);
    terminar_trabajos(indice, &trabajos_lineas);
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 2);
    let trabajos_ideas = tomar_trabajos(indice);
    let ideas_y_decisiones: Vec<String> = trabajos_ideas.iter().map(|t| t.objetivo.clone()).collect();
    assert_eq!(ideas_y_decisiones, ["ideas:motor", "decisiones:general"]);
    assert_eq!(cargar_plan(datos, "demo").unwrap().unwrap().terminado, None);

    marcar(datos, &ideas_y_decisiones, EstadoManifiesto::Hecho);
    terminar_trabajos(indice, &trabajos_ideas);
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 0);

    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some("Reconstrucción demo: terminada")
    );
    assert_eq!(avanzar(indice, proyecto, datos).unwrap(), 0);
    assert!(tomar_objetivos(indice).is_empty());
}

#[test]
fn linea_parte_los_meses_que_pasan_el_tope() {
    let largo = |fecha: &str| Hecho {
        texto: format!("{} [fuente: conv:codex:s1#m1].", "x".repeat(70_000)),
        ..hecho(TipoHecho::Cambio, fecha, "Cambio largo", &[])
    };
    let corto = hecho(TipoHecho::Cambio, "2026-04-01", "Ajuste", &[]);
    let hechos = vec![largo("2026-03-03"), largo("2026-03-01"), corto.clone(), largo("2026-03-02")];

    let objetivos = objetivos_de_fase(Fase::Linea, &hechos, &proyecto(PROYECTO_COMPONENTES));

    let reparto: Vec<(String, Vec<String>)> = objetivos
        .iter()
        .map(|(objetivo, suyos)| (objetivo.clone(), suyos.iter().map(|hecho| hecho.fecha.to_string()).collect()))
        .collect();
    assert_eq!(
        reparto,
        [
            ("linea:2026-03:1".to_owned(), vec!["2026-03-01".to_owned(), "2026-03-02".to_owned()]),
            ("linea:2026-03:2".to_owned(), vec!["2026-03-03".to_owned()]),
            ("linea:2026-04".to_owned(), vec!["2026-04-01".to_owned()]),
        ]
    );
    for (objetivo, suyos) in &objetivos {
        assert!(hechos_en_texto(suyos).chars().count() <= TOPE_LOTE_CARACTERES, "{objetivo}");
    }
    assert_eq!(
        hechos_en_texto(&[&corto]),
        "- 2026-04-01 [cambio] Ajuste: Ajuste [fuente: conv:codex:s1#m1].\n"
    );
}

// ---------------------------------------------------------------------------------------------
// Armado: páginas de componentes y ficha
// ---------------------------------------------------------------------------------------------

const PROYECTO_ARMADO: &str = r#"
nombre = "Demo"
slug = "demo"
componentes = ["motor-demo", "loader-demo"]
"#;

/// Como `hecho`, pero con la referencia que cita, tanto en su texto como en sus `fuentes`.
fn hecho_citando(
    tipo: TipoHecho,
    fecha: &str,
    titulo: &str,
    componentes: &[&str],
    referencia: &str,
) -> Hecho {
    Hecho {
        texto: format!("{titulo} [fuente: {referencia}]."),
        fuentes: vec![referencia.to_owned()],
        ..hecho(tipo, fecha, titulo, componentes)
    }
}

/// Una página de componente que cumple la regla del notario: cada sección cita una referencia.
fn pagina_citando(referencias: [&str; 3]) -> String {
    let [que_es, estado, historia] = referencias;
    format!(
        "## Qué es\n\nMotor de turnos del demo [fuente: {que_es}].\n\n\
         ## Estado actual\n\nFunciona por lotes [fuente: {estado}].\n\n\
         ## Historia\n\n- 2026-01-10: nace el motor [fuente: {historia}].\n"
    )
}

/// Guarda `hechos` como el lote leído, aprueba el plan y encola el armado de la primera fase.
fn preparar_armado(taller: &Taller, hechos: &[Hecho]) {
    guardar_hechos(&taller.datos, "demo", "L0001", hechos).unwrap();
    let mut plan = cargar_plan(&taller.datos, "demo").unwrap().unwrap();
    plan.aprobado_tokens = Some(1_000_000);
    plan.aprobado = Some(Utc::now());
    guardar_plan(&taller.datos, &plan).unwrap();
    avanzar(&taller.escriba.indice, &taller.proyecto, &taller.datos).unwrap();
}

#[test]
fn componente_se_arma_con_sus_hechos() {
    let pagina = pagina_citando(["conv:codex:s1#m1", "conv:codex:s1#m2", "conv:codex:s1#m2"]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(pagina, 10)]);
    preparar_armado(
        &taller,
        &[
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor nuevo", &["motor-demo"], "conv:codex:s1#m1"),
            hecho_citando(TipoHecho::Estado, "2026-01-12", "Turnos por lotes", &["motor-demo"], "conv:codex:s1#m2"),
            hecho_citando(TipoHecho::Cambio, "2026-01-11", "Cargador de recursos", &["loader-demo"], "conv:codex:s1#m3"),
        ],
    );

    // El primer trabajo es el de `motor-demo`: los componentes salen en el orden del proyecto.
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 1, "{recibido:#?}");
    assert!(recibido[0].starts_with(instrucciones::COMPONENTE), "{}", recibido[0]);
    assert!(recibido[0].contains("motor-demo"), "{}", recibido[0]);
    assert!(
        recibido[0].contains("Motor nuevo") && recibido[0].contains("Turnos por lotes"),
        "{}",
        recibido[0]
    );
    assert!(!recibido[0].contains("Cargador de recursos"), "{}", recibido[0]);

    let (pagina, cuerpo) = taller.escriba.biblioteca.leer_componente("demo", "motor-demo").unwrap().unwrap();
    assert_eq!(pagina.origen, Origen::Reconstruido);
    assert_eq!(pagina.proyecto, "demo");
    assert_eq!(pagina.fuentes, ["conv:codex:s1#m1", "conv:codex:s1#m2"]);
    assert!(pagina.incorporados.is_empty(), "una página armada empieza sin cambios incorporados");
    assert!(cuerpo.contains("## Qué es") && cuerpo.contains("## Historia"), "{cuerpo}");
    let manifiesto = leer_manifiesto(&taller.datos, "demo", "componente:motor-demo").unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, ["COMP:demo:motor-demo"]);
    let indexado = taller.escriba.indice.obtener("COMP:demo:motor-demo").unwrap().unwrap();
    assert!(indexado.cuerpo.contains("Funciona por lotes"), "{}", indexado.cuerpo);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
    // Lo del otro componente queda para su propio trabajo.
    assert!(leer_manifiesto(&taller.datos, "demo", "componente:loader-demo").unwrap().is_none());
}

#[test]
fn componente_rechaza_secciones_faltantes() {
    let completa = pagina_citando(["conv:codex:s1#m1"; 3]);
    let sin_historia = completa.split("## Historia").next().unwrap().to_owned();
    let hechos = [hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor nuevo", &["motor-demo"], "conv:codex:s1#m1")];
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![(sin_historia.clone(), 10), (completa, 10)],
    );
    preparar_armado(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    assert!(error_de_correccion(&recibido[1]).contains("## Historia"), "{}", recibido[1]);
    let (_, cuerpo) = taller.escriba.biblioteca.leer_componente("demo", "motor-demo").unwrap().unwrap();
    assert!(cuerpo.contains("## Historia"), "{cuerpo}");

    // Si las dos respuestas son inválidas, no se escribe nada y el trabajo falla.
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![(sin_historia.clone(), 10), (sin_historia, 10)],
    );
    preparar_armado(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 2);
    assert!(taller.escriba.biblioteca.leer_componente("demo", "motor-demo").unwrap().is_none());
    assert!(leer_manifiesto(&taller.datos, "demo", "componente:motor-demo").unwrap().is_none());
    assert!(taller.escriba.indice.obtener("COMP:demo:motor-demo").unwrap().is_none());
}

#[test]
fn pagina_de_componente_exige_orden_limite_y_citas() {
    let refs = HashSet::from(["conv:codex:s1#m1".to_owned()]);
    let valida = pagina_citando(["conv:codex:s1#m1"; 3]);

    // Pasa tal cual y también con el envoltorio de bloque de código que ponen los modelos.
    assert_eq!(validar_pagina_componente(&valida, &refs).unwrap(), valida.trim());
    let envuelta = format!("```markdown\n{valida}```");
    assert_eq!(validar_pagina_componente(&envuelta, &refs).unwrap(), valida.trim());

    let desordenada = "## Qué es\n\nA [fuente: conv:codex:s1#m1].\n\n\
                       ## Historia\n\nB [fuente: conv:codex:s1#m1].\n\n\
                       ## Estado actual\n\nC [fuente: conv:codex:s1#m1].";
    let error = validar_pagina_componente(desordenada, &refs).unwrap_err();
    assert!(format!("{error:#}").contains("orden"), "{error:#}");

    let sin_estado = valida.replace("## Estado actual", "## Situación");
    let error = validar_pagina_componente(&sin_estado, &refs).unwrap_err();
    assert!(format!("{error:#}").contains("## Estado actual"), "{error:#}");

    let larga = format!("{valida}\n- {} [fuente: conv:codex:s1#m1].\n", "palabra ".repeat(600));
    let error = validar_pagina_componente(&larga, &refs).unwrap_err();
    assert!(format!("{error:#}").contains("4000"), "{error:#}");

    let ajena = valida.replace("Funciona por lotes [fuente: conv:codex:s1#m1]", "Funciona [fuente: conv:codex:otra#m9]");
    let error = validar_pagina_componente(&ajena, &refs).unwrap_err();
    assert!(format!("{error:#}").contains("conv:codex:otra#m9"), "{error:#}");

    let sin_cita = valida.replace(" [fuente: conv:codex:s1#m1].\n\n## Estado", ".\n\n## Estado");
    assert!(validar_pagina_componente(&sin_cita, &refs).is_err());
}

#[test]
fn componente_conserva_los_hechos_mas_recientes_que_caben() {
    // Tres hechos de ~72 000 caracteres: los dos más recientes caben en el tope y el más
    // antiguo queda fuera, con su referencia.
    let largo = |fecha: &str, titulo: &str, referencia: &str| Hecho {
        texto: format!("{} [fuente: {referencia}].", "palabra ".repeat(9_000)),
        ..hecho_citando(TipoHecho::Cambio, fecha, titulo, &["motor-demo"], referencia)
    };
    let hechos = [
        largo("2026-01-01", "Cambio antiguo", "conv:codex:s1#m1"),
        largo("2026-01-02", "Cambio medio", "conv:codex:s1#m2"),
        largo("2026-01-03", "Cambio reciente", "conv:codex:s1#m3"),
    ];
    let cita_la_antigua = pagina_citando(["conv:codex:s1#m1"; 3]);
    let cita_las_nuevas = pagina_citando(["conv:codex:s1#m2", "conv:codex:s1#m3", "conv:codex:s1#m3"]);
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![(cita_la_antigua, 10), (cita_las_nuevas, 10)],
    );
    preparar_armado(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{}", recibido.len());
    assert!(recibido[0].contains("Cambio medio") && recibido[0].contains("Cambio reciente"));
    assert!(!recibido[0].contains("Cambio antiguo"));
    assert!(
        recibido[0].contains("Hechos anteriores que no caben y quedaron fuera: 1"),
        "el prompt debe decir cuántos hechos quedaron fuera"
    );
    // La referencia del hecho que no entró no es válida para esta página.
    assert!(error_de_correccion(&recibido[1]).contains("conv:codex:s1#m1"), "{}", recibido[1]);
    let (pagina, _) = taller.escriba.biblioteca.leer_componente("demo", "motor-demo").unwrap().unwrap();
    assert_eq!(pagina.fuentes, ["conv:codex:s1#m2", "conv:codex:s1#m3"]);
}

const FICHA_VALIDA: &str = "## Qué es\n\nHerramienta de ejemplo con un motor de turnos [fuente: conv:codex:s1#m2].\n\n\
                            ## Componentes\n\n- motor-demo: motor de turnos [fuente: conv:codex:s1#m2].\n\n\
                            ## Estado y reglas clave\n\n- La interfaz está estable [fuente: conv:codex:s1#m3].\n";

/// Un taller con la página de `motor-demo` ya armada y el armado de la ficha en cola. Los
/// hechos son dos cambios del componente (`m1` y `m2`) y un estado sin componente (`m3`); la
/// página solo cita `m2`. `respuestas_ficha` son las que el guion da después de la página.
fn taller_para_ficha(respuestas_ficha: &[&str]) -> Taller {
    let mut respuestas = vec![(pagina_citando(["conv:codex:s1#m2"; 3]), 10)];
    respuestas.extend(respuestas_ficha.iter().map(|texto| ((*texto).to_owned(), 10)));
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], respuestas);
    preparar_armado(
        &taller,
        &[
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor nuevo", &["motor-demo"], "conv:codex:s1#m1"),
            hecho_citando(TipoHecho::Cambio, "2026-01-12", "Turnos por lotes", &["motor-demo"], "conv:codex:s1#m2"),
            hecho_citando(TipoHecho::Estado, "2026-01-20", "Interfaz estable", &[], "conv:codex:s1#m3"),
        ],
    );
    // Al terminar la página, el escriba encola la ficha.
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert_eq!(taller.proveedor.recibido().len(), 1);
    taller
}

#[test]
fn ficha_reconstruida_cita_componentes_y_estado() {
    let taller = taller_para_ficha(&[FICHA_VALIDA]);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    assert!(recibido[1].starts_with(instrucciones::FICHA_RECONSTRUIDA), "{}", recibido[1]);
    // Entran las páginas de los componentes y los hechos de estado, no los cambios sueltos.
    assert!(recibido[1].contains("nace el motor"), "{}", recibido[1]);
    assert!(recibido[1].contains("Interfaz estable"), "{}", recibido[1]);
    assert!(!recibido[1].contains("Turnos por lotes"), "{}", recibido[1]);

    let ficha = taller.escriba.biblioteca.leer_ficha("demo").unwrap().unwrap();
    for seccion in ["## Qué es", "## Componentes", "## Estado y reglas clave"] {
        assert!(ficha.contains(seccion), "{ficha}");
    }
    assert!(ficha.contains("[fuente: conv:codex:s1#m2]") && ficha.contains("[fuente: conv:codex:s1#m3]"), "{ficha}");
    let indexada = taller.escriba.indice.obtener("FICHA:demo").unwrap().unwrap();
    assert!(indexada.cuerpo.contains("Herramienta de ejemplo"), "{}", indexada.cuerpo);
    let manifiesto = leer_manifiesto(&taller.datos, "demo", "ficha").unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, ["FICHA:demo"]);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn ficha_solo_admite_citas_de_sus_paginas_y_hechos_de_estado() {
    // `m1` es de un cambio del componente que su página no cita: la ficha no puede usarla.
    let con_cita_ajena = FICHA_VALIDA.replace("[fuente: conv:codex:s1#m3]", "[fuente: conv:codex:s1#m1]");
    let taller = taller_para_ficha(&[&con_cita_ajena, FICHA_VALIDA]);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 3, "{recibido:#?}");
    assert!(error_de_correccion(&recibido[2]).contains("conv:codex:s1#m1"), "{}", recibido[2]);
    let ficha = taller.escriba.biblioteca.leer_ficha("demo").unwrap().unwrap();
    assert!(ficha.contains("[fuente: conv:codex:s1#m3]"), "{ficha}");
}

#[test]
fn ficha_sin_material_no_llama_al_modelo() {
    // Sin páginas de componentes ni hechos de estado no hay nada que citar: la ficha mínima se
    // queda como está y el manifiesto cierra la fase para que la reconstrucción siga.
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], Vec::new());
    preparar_armado(
        &taller,
        &[hecho_citando(TipoHecho::Cambio, "2026-01-10", "Ajuste general", &[], "conv:codex:s1#m1")],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert!(taller.proveedor.recibido().is_empty());
    assert_eq!(taller.escriba.biblioteca.leer_ficha("demo").unwrap(), None);
    let manifiesto = leer_manifiesto(&taller.datos, "demo", "ficha").unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert!(manifiesto.escritos.is_empty(), "{manifiesto:?}");
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Armado: línea de tiempo
// ---------------------------------------------------------------------------------------------

/// Guarda `hechos` como el lote leído, da por armada la ficha, aprueba el plan y encola la
/// línea. Los hechos de estas pruebas no nombran componentes: esa fase no tiene objetivos.
fn preparar_linea(taller: &Taller, hechos: &[Hecho]) {
    marcar(&taller.datos, &["ficha".to_owned()], EstadoManifiesto::Hecho);
    preparar_armado(taller, hechos);
}

/// Respuesta de la línea con un cambio por `(fecha, título, texto)`, sin componentes ni pendiente.
fn respuesta_linea(cambios: &[(&str, &str, &str)]) -> String {
    let cambios: Vec<Value> = cambios
        .iter()
        .map(|(fecha, titulo, texto)| {
            json!({"fecha": fecha, "titulo": titulo, "texto": texto, "componentes": [], "pendiente": ""})
        })
        .collect();
    json!({ "cambios": cambios }).to_string()
}

/// Los cambios guardados de `demo`, ordenados por id.
fn cambios_guardados(taller: &Taller) -> Vec<(Cambio, String)> {
    let mut cambios = taller.escriba.biblioteca.listar_cambios("demo").unwrap();
    cambios.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    cambios
}

fn dia(texto: &str) -> NaiveDate {
    texto.parse().unwrap()
}

fn desconocido() -> Agente {
    Agente {
        herramienta: "desconocido".to_owned(),
        modelo: None,
    }
}

#[test]
fn linea_toma_el_agente_de_la_conversacion_citada() {
    let respuesta = json!({"cambios": [{
        "fecha": "2026-01-10",
        "titulo": "Motor de turnos",
        "texto": "Se agregó el motor de turnos [fuente: conv:opencode:s1#m2].",
        "componentes": ["motor-demo"],
        "pendiente": "Falta el cargador [fuente: conv:opencode:s1#m3]."
    }]})
    .to_string();
    // La copia corre en `D:/demo`, que es una ubicación del proyecto, como toda copia real.
    let texto_proyecto = format!("{PROYECTO_ARMADO}\n[[ubicaciones]]\nruta = \"D:/demo\"\ntipo = \"carpeta\"\n");
    let taller = taller_con_proyecto(&texto_proyecto, &[(1, 3)], vec![(respuesta, 10)]);
    let mut opencode = conversacion(
        "opencode",
        "s1",
        &["pide el motor".to_owned(), "listo el motor".to_owned(), "y el cargador".to_owned()],
    );
    opencode.modelo = Some("modelo-demo".to_owned());
    // Cuentan la edición y la prueba del mensaje que cita el texto (m2). Las de m3 no: el
    // pendiente lo cita, pero dice lo que falta, no lo que se hizo.
    opencode.ediciones = vec![
        Edicion { ruta: "src/motor.rs".to_owned(), n_mensaje: 2 },
        Edicion { ruta: "src/cargador.rs".to_owned(), n_mensaje: 3 },
    ];
    opencode.pruebas = vec![
        ExtractoPrueba {
            comando: "cargo test motor".to_owned(),
            extracto: "test result: ok. 3 passed".to_owned(),
            n_mensaje: 2,
            exit_code: Some(0),
        },
        ExtractoPrueba {
            comando: "cargo test cargador".to_owned(),
            extracto: "test result: FAILED. 1 failed".to_owned(),
            n_mensaje: 3,
            exit_code: Some(101),
        },
    ];
    guardar_conversacion(taller.escriba.biblioteca.raiz(), &opencode);
    preparar_linea(
        &taller,
        &[
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor de turnos", &[], "conv:opencode:s1#m2"),
            hecho_citando(TipoHecho::Cambio, "2026-01-11", "Cargador a medias", &[], "conv:opencode:s1#m3"),
        ],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 1, "{recibido:#?}");
    assert!(recibido[0].starts_with(instrucciones::LINEA), "{}", recibido[0]);
    assert!(recibido[0].contains("Mes: 2026-01\n"), "{}", recibido[0]);
    assert!(
        recibido[0].contains("Motor de turnos") && recibido[0].contains("Cargador a medias"),
        "{}",
        recibido[0]
    );
    let cambios = cambios_guardados(&taller);
    assert_eq!(cambios.len(), 1, "{cambios:#?}");
    let (cambio, cuerpo) = &cambios[0];
    let id = id_reconstruido(dia("2026-01-10"), 1, "linea:2026-01");
    assert_eq!(cambio.id, id);
    assert_eq!(
        cambio.agente,
        Agente {
            herramienta: "opencode".to_owned(),
            modelo: Some("modelo-demo".to_owned()),
        }
    );
    assert_eq!(
        cambio.archivos,
        [ArchivoTocado {
            ruta: "src/motor.rs".to_owned(),
            fuente: FuenteArchivo::Conversacion,
        }]
    );
    assert_eq!(
        cambio.verificacion,
        Verificacion {
            estado: "con_pruebas".to_owned(),
            pruebas: vec![Prueba {
                que: "cargo test motor".to_owned(),
                donde: "D:/demo".to_owned(),
                resultado: ResultadoPrueba::Paso,
                evidencia: "test result: ok. 3 passed".to_owned(),
            }],
        }
    );
    assert_eq!(
        cambio.ubicacion,
        Ubicacion {
            carpeta: "D:/demo".to_owned(),
            rama: None,
            commit: None,
            integracion: EstadoIntegracion::Desconocido,
        }
    );
    assert_eq!(cambio.origen, Origen::Reconstruido);
    assert_eq!(cambio.acta_id, None);
    assert_eq!(cambio.proyecto, "demo");
    assert_eq!(cambio.fecha, Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap());
    assert_eq!(cambio.titulo, "Motor de turnos");
    assert_eq!(cambio.componentes, ["motor-demo"]);
    assert_eq!(cambio.pendiente, "Falta el cargador [fuente: conv:opencode:s1#m3].");
    assert_eq!(cambio.fuentes, ["conv:opencode:s1#m2", "conv:opencode:s1#m3"]);
    assert!(cambio.commits.is_empty(), "{cambio:?}");
    assert_eq!(cuerpo.trim(), "Se agregó el motor de turnos [fuente: conv:opencode:s1#m2].");

    let indexado = taller.escriba.indice.obtener(&id).unwrap().unwrap();
    assert!(indexado.cuerpo.contains("motor de turnos"), "{}", indexado.cuerpo);
    let historial = taller.escriba.indice.historial_archivo("demo", "src/motor.rs").unwrap();
    assert_eq!(historial.len(), 1, "{historial:?}");
    assert_eq!(historial[0].cambio_id, id);
    let manifiesto = leer_manifiesto(&taller.datos, "demo", "linea:2026-01").unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, [id]);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn linea_con_fuentes_mezcladas_queda_desconocido() {
    let respuesta = respuesta_linea(&[
        (
            "2026-01-10",
            "Motor y cargador",
            "Se agregó el motor [fuente: conv:codex:s1#m1].\n\nSe agregó el cargador [fuente: conv:opencode:s1#m1].",
        ),
        ("2026-01-12", "Notas del diseño", "Se escribieron las notas [fuente: doc:d:/demo/notas.md]."),
    ]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(respuesta, 10)]);
    let mut opencode = conversacion("opencode", "s1", &["el cargador".to_owned()]);
    opencode.modelo = Some("modelo-demo".to_owned());
    guardar_conversacion(taller.escriba.biblioteca.raiz(), &opencode);
    preparar_linea(
        &taller,
        &[
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor", &[], "conv:codex:s1#m1"),
            hecho_citando(TipoHecho::Cambio, "2026-01-11", "Cargador", &[], "conv:opencode:s1#m1"),
            hecho_citando(TipoHecho::Cambio, "2026-01-12", "Notas", &[], "doc:d:/demo/notas.md"),
        ],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let cambios = cambios_guardados(&taller);
    assert_eq!(cambios.len(), 2, "{cambios:#?}");
    let (mezclado, documento) = (&cambios[0].0, &cambios[1].0);
    assert_eq!(mezclado.id, id_reconstruido(dia("2026-01-10"), 1, "linea:2026-01"));
    assert_eq!(documento.id, id_reconstruido(dia("2026-01-12"), 2, "linea:2026-01"));
    // Dos herramientas: no se sabe cuál hizo el cambio. Las dos copias tienen el mismo cwd.
    assert_eq!(mezclado.agente, desconocido());
    assert_eq!(mezclado.ubicacion.carpeta, "D:/demo");
    assert_eq!(mezclado.fuentes, ["conv:codex:s1#m1", "conv:opencode:s1#m1"]);
    // Sin conversaciones ni commits citados no hay autor ni carpeta.
    assert_eq!(documento.agente, desconocido());
    assert_eq!(
        documento.ubicacion,
        Ubicacion {
            carpeta: "desconocida".to_owned(),
            rama: None,
            commit: None,
            integracion: EstadoIntegracion::Desconocido,
        }
    );
    assert!(documento.archivos.is_empty(), "{documento:?}");
    assert_eq!(documento.verificacion.estado, "sin_probar");
    assert!(documento.verificacion.pruebas.is_empty());
}

/// Un cambio reconstruido mínimo, como el que dejaría un intento anterior de la línea.
fn cambio_reconstruido(id: &str, fecha: DateTime<Utc>) -> Cambio {
    Cambio {
        id: id.to_owned(),
        acta_id: None,
        proyecto: "demo".to_owned(),
        fecha,
        agente: desconocido(),
        titulo: "Cambio de un intento anterior".to_owned(),
        componentes: Vec::new(),
        ubicacion: Ubicacion {
            carpeta: "desconocida".to_owned(),
            rama: None,
            commit: None,
            integracion: EstadoIntegracion::Desconocido,
        },
        archivos: Vec::new(),
        commits: Vec::new(),
        verificacion: Verificacion {
            estado: "sin_probar".to_owned(),
            pruebas: Vec::new(),
        },
        pendiente: String::new(),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m1".to_owned()],
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    }
}

#[test]
fn linea_reintentada_no_duplica() {
    let respuesta =
        respuesta_linea(&[("2026-01-10", "Motor de turnos", "Se agregó el motor [fuente: conv:codex:s1#m1].")]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(respuesta, 10)]);
    preparar_linea(
        &taller,
        &[hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor de turnos", &[], "conv:codex:s1#m1")],
    );
    // Un intento anterior alcanzó a escribir dos cambios y se cortó antes de cerrar el manifiesto.
    let objetivo = "linea:2026-01";
    let viejos = [
        id_reconstruido(dia("2026-01-03"), 1, objetivo),
        id_reconstruido(dia("2026-01-04"), 2, objetivo),
    ];
    for (numero, id) in viejos.iter().enumerate() {
        let fecha = Utc.with_ymd_and_hms(2026, 1, 3 + numero as u32, 12, 0, 0).unwrap();
        let cambio = cambio_reconstruido(id, fecha);
        let cuerpo = "Cambio viejo [fuente: conv:codex:s1#m1].";
        taller.escriba.biblioteca.guardar_cambio(&cambio, cuerpo, "guion").unwrap();
        taller.escriba.indice.indexar(&doc_de_cambio(&cambio, cuerpo)).unwrap();
    }
    let manifiesto = Manifiesto {
        objetivo: objetivo.to_owned(),
        estado: EstadoManifiesto::EnProgreso,
        escritos: viejos.to_vec(),
    };
    guardar_manifiesto(&taller.datos, "demo", &manifiesto).unwrap();
    assert_eq!(cambios_guardados(&taller).len(), 2);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let nuevo = id_reconstruido(dia("2026-01-10"), 1, objetivo);
    let ids: Vec<String> = cambios_guardados(&taller).into_iter().map(|(cambio, _)| cambio.id).collect();
    assert_eq!(ids, [nuevo.clone()]);
    for viejo in &viejos {
        assert!(taller.escriba.indice.obtener(viejo).unwrap().is_none(), "{viejo} sigue en el índice");
    }
    assert!(taller.escriba.indice.obtener(&nuevo).unwrap().is_some());
    let manifiesto = leer_manifiesto(&taller.datos, "demo", objetivo).unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, [nuevo]);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn linea_rechaza_fecha_fuera_del_mes() {
    let texto = "Se agregó el motor [fuente: conv:codex:s1#m1].";
    let fuera = respuesta_linea(&[("2026-02-01", "Motor de turnos", texto)]);
    let dentro = respuesta_linea(&[("2026-01-31", "Motor de turnos", texto)]);
    let hechos = [hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor de turnos", &[], "conv:codex:s1#m1")];
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(fuera.clone(), 10), (dentro, 10)]);
    preparar_linea(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    assert!(error_de_correccion(&recibido[1]).contains("fecha fuera del mes"), "{}", recibido[1]);
    let cambios = cambios_guardados(&taller);
    assert_eq!(cambios.len(), 1, "{cambios:#?}");
    assert_eq!(cambios[0].0.fecha, Utc.with_ymd_and_hms(2026, 1, 31, 12, 0, 0).unwrap());

    // Si las dos respuestas caen fuera del mes, no se escribe nada y el trabajo falla.
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(fuera.clone(), 10), (fuera, 10)]);
    preparar_linea(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 2);
    assert!(cambios_guardados(&taller).is_empty());
    assert!(leer_manifiesto(&taller.datos, "demo", "linea:2026-01").unwrap().is_none());
}

#[test]
fn id_reconstruido_es_determinista() {
    let fecha = dia("2026-10-05");

    let id = id_reconstruido(fecha, 1, "linea:2026-10");

    assert_eq!(id, id_reconstruido(fecha, 1, "linea:2026-10"));
    let sufijo = id.strip_prefix("C-20261005-000001-").unwrap_or_else(|| panic!("{id}"));
    assert_eq!(sufijo, &huella("linea:2026-10")[..4]);
    assert!(sufijo.len() == 4 && sufijo.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
    assert!(id_reconstruido(fecha, 12, "linea:2026-10").starts_with("C-20261005-000012-"));
    // Otra parte del mismo mes no repite los ids.
    assert_ne!(id, id_reconstruido(fecha, 1, "linea:2026-10:2"));
}

#[test]
fn linea_deriva_ubicacion_y_archivos_de_los_commits() {
    let repos = tempfile::tempdir().unwrap();
    let repo = repos.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let fecha = "2026-01-10T10:00:00+00:00";
    git_prueba(&repo, &["init", "-q", "-b", "main"], fecha);
    fs::write(repo.join("motor.rs"), "uno").unwrap();
    git_prueba(&repo, &["add", "."], fecha);
    git_prueba(&repo, &["commit", "-q", "-m", "Motor"], fecha);
    git_prueba(&repo, &["checkout", "-q", "-b", "codex/demo"], fecha);
    fs::write(repo.join("cargador.rs"), "dos").unwrap();
    git_prueba(&repo, &["add", "."], fecha);
    git_prueba(&repo, &["commit", "-q", "-m", "Cargador"], fecha);
    git_prueba(&repo, &["checkout", "-q", "main"], fecha);
    let commits = git::log(&repo).unwrap();
    let principal = commits.iter().find(|commit| commit.mensaje == "Motor").unwrap().hash.clone();
    let en_rama = commits.iter().find(|commit| commit.mensaje == "Cargador").unwrap().hash.clone();
    let perdido = "f".repeat(40);
    let ruta = repo.to_string_lossy().replace('\\', "/");
    // La ubicación que no es git no se consulta.
    let texto_proyecto = format!(
        "nombre = \"Demo\"\nslug = \"demo\"\n\n\
         [[ubicaciones]]\nruta = \"D:/demo\"\ntipo = \"carpeta\"\n\n\
         [[ubicaciones]]\nruta = \"{ruta}\"\ntipo = \"git\"\nrama_principal = \"main\"\n"
    );
    let respuesta = respuesta_linea(&[
        ("2026-01-10", "Motor", &format!("Se agregó el motor [fuente: commit:{principal}].")),
        ("2026-01-11", "Cargador", &format!("Se agregó el cargador [fuente: commit:{en_rama}].")),
        ("2026-01-12", "Commit perdido", &format!("Un commit que ya no está [fuente: commit:{perdido}].")),
    ]);
    let taller = taller_con_proyecto(&texto_proyecto, &[(1, 3)], vec![(respuesta, 10)]);
    preparar_linea(
        &taller,
        &[
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Motor", &[], &format!("commit:{principal}")),
            hecho_citando(TipoHecho::Cambio, "2026-01-11", "Cargador", &[], &format!("commit:{en_rama}")),
            hecho_citando(TipoHecho::Cambio, "2026-01-12", "Perdido", &[], &format!("commit:{perdido}")),
        ],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let cambios = cambios_guardados(&taller);
    assert_eq!(cambios.len(), 3, "{cambios:#?}");
    let (motor, cargador, sin_ubicacion) = (&cambios[0].0, &cambios[1].0, &cambios[2].0);
    assert_eq!(motor.agente, desconocido());
    assert_eq!(
        motor.ubicacion,
        Ubicacion {
            carpeta: ruta.clone(),
            rama: None,
            commit: Some(principal.clone()),
            integracion: EstadoIntegracion::IntegradoEnPrincipal,
        }
    );
    assert_eq!(motor.commits, [principal]);
    assert_eq!(
        motor.archivos,
        [ArchivoTocado {
            ruta: "motor.rs".to_owned(),
            fuente: FuenteArchivo::Git,
        }]
    );
    assert_eq!(cargador.ubicacion.carpeta, ruta);
    assert_eq!(cargador.ubicacion.integracion, EstadoIntegracion::EnRama);
    assert_eq!(
        cargador.archivos,
        [ArchivoTocado {
            ruta: "cargador.rs".to_owned(),
            fuente: FuenteArchivo::Git,
        }]
    );
    // Un commit que no está en ninguna ubicación queda en `commits`, sin archivos ni carpeta.
    assert_eq!(sin_ubicacion.commits, [perdido.clone()]);
    assert_eq!(
        sin_ubicacion.ubicacion,
        Ubicacion {
            carpeta: "desconocida".to_owned(),
            rama: None,
            commit: Some(perdido),
            integracion: EstadoIntegracion::Desconocido,
        }
    );
    assert!(sin_ubicacion.archivos.is_empty(), "{sin_ubicacion:?}");
}

#[test]
fn linea_guarda_las_ediciones_relativas_a_la_ubicacion() {
    // La conversación corre en `repo/sub`, una subcarpeta de la ubicación `repo`: las rutas de
    // sus ediciones se resuelven contra el cwd y se guardan relativas a la ubicación, como en
    // las actas, para que coincidan con las de git y con las que consulta el historial.
    let repos = tempfile::tempdir().unwrap();
    let repo = repos.path().join("repo");
    fs::create_dir_all(repo.join("sub")).unwrap();
    let fecha = "2026-01-10T10:00:00+00:00";
    git_prueba(&repo, &["init", "-q", "-b", "main"], fecha);
    fs::write(repo.join("sub/a.rs"), "uno").unwrap();
    git_prueba(&repo, &["add", "."], fecha);
    git_prueba(&repo, &["commit", "-q", "-m", "Archivo a"], fecha);
    let hash = git::log(&repo).unwrap()[0].hash.clone();
    let ruta = repo.to_string_lossy().replace('\\', "/");
    let fuera = repos.path().join("fuera/d.rs").to_string_lossy().replace('\\', "/");
    let texto_proyecto = format!(
        "nombre = \"Demo\"\nslug = \"demo\"\n\n\
         [[ubicaciones]]\nruta = \"{ruta}\"\ntipo = \"git\"\nrama_principal = \"main\"\n"
    );
    let respuesta = respuesta_linea(&[(
        "2026-01-10",
        "Archivos del módulo",
        &format!("Se tocaron los archivos [fuente: conv:codex:s2#m2]. Y se hizo commit [fuente: commit:{hash}]."),
    )]);
    let taller = taller_con_proyecto(&texto_proyecto, &[(1, 3)], vec![(respuesta, 10)]);
    let mut codex = conversacion("codex", "s2", &["pide".to_owned(), "hecho".to_owned()]);
    codex.cwd = format!("{ruta}/sub");
    codex.ediciones = [
        // Absoluta, debajo del cwd.
        format!("{ruta}/sub/a.rs"),
        // Relativa al cwd.
        "b.rs".to_owned(),
        // Absoluta, dentro de la ubicación pero fuera del cwd.
        format!("{ruta}/otra/c.rs"),
        // Fuera del proyecto: no se guarda.
        fuera,
    ]
    .into_iter()
    .map(|ruta| Edicion { ruta, n_mensaje: 2 })
    .collect();
    guardar_conversacion(taller.escriba.biblioteca.raiz(), &codex);
    preparar_linea(
        &taller,
        &[
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Archivos", &[], "conv:codex:s2#m2"),
            hecho_citando(TipoHecho::Cambio, "2026-01-10", "Commit", &[], &format!("commit:{hash}")),
        ],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let cambios = cambios_guardados(&taller);
    assert_eq!(cambios.len(), 1, "{cambios:#?}");
    let cambio = &cambios[0].0;
    // `sub/a.rs` lo tocan la conversación y el commit: queda una sola vez, como edición.
    let conversacion = |ruta: &str| ArchivoTocado {
        ruta: ruta.to_owned(),
        fuente: FuenteArchivo::Conversacion,
    };
    assert_eq!(cambio.archivos, [conversacion("otra/c.rs"), conversacion("sub/a.rs"), conversacion("sub/b.rs")]);
    let historial = taller.escriba.indice.historial_archivo("demo", "sub/a.rs").unwrap();
    assert_eq!(historial.len(), 1, "{historial:?}");
    assert_eq!(historial[0].cambio_id, cambio.id);
}

// ---------------------------------------------------------------------------------------------
// Armado: ideas y decisiones
// ---------------------------------------------------------------------------------------------

/// Guarda `hechos` como el lote leído, da por armados los componentes, la ficha y la línea,
/// aprueba el plan y encola las ideas y las decisiones.
fn preparar_ideas(taller: &Taller, hechos: &[Hecho]) {
    for fase in [Fase::Componentes, Fase::Ficha, Fase::Linea] {
        let objetivos: Vec<String> = objetivos_de_fase(fase, hechos, &taller.proyecto)
            .into_iter()
            .map(|(objetivo, _)| objetivo)
            .collect();
        marcar(&taller.datos, &objetivos, EstadoManifiesto::Hecho);
    }
    preparar_armado(taller, hechos);
}

/// Una idea de la respuesta del armado: cada texto cita la referencia que le toca de `citas`
/// (qué es, por qué se detuvo, qué falta).
fn idea_json(titulo: &str, estado: &str, componentes: &[&str], fecha: &str, citas: [&str; 3]) -> Value {
    let [que_es, por_que, que_falta] = citas;
    json!({
        "titulo": titulo,
        "estado": estado,
        "componentes": componentes,
        "fecha": fecha,
        "que_es": format!("Distribuir las actualizaciones del launcher por un bucket [fuente: {que_es}]."),
        "por_que_se_detuvo": format!("Quedó sin retomar [fuente: {por_que}]."),
        "que_falta": format!("Falta elegir el servidor [fuente: {que_falta}]."),
    })
}

fn respuesta_ideas(ideas: &[Value]) -> String {
    json!({ "ideas": ideas }).to_string()
}

/// Una decisión de la respuesta del armado, con dos párrafos que citan `citas`.
fn decision_json(titulo: &str, estado: &str, componentes: &[&str], fecha: &str, citas: [&str; 2]) -> Value {
    let [primera, segunda] = citas;
    json!({
        "titulo": titulo,
        "estado": estado,
        "componentes": componentes,
        "fecha": fecha,
        "texto": format!(
            "Se descartó el servidor propio para el launcher [fuente: {primera}].\n\n\
             Se prefirió un bucket público [fuente: {segunda}]."
        ),
    })
}

fn respuesta_decisiones(decisiones: &[Value]) -> String {
    json!({ "decisiones": decisiones }).to_string()
}

fn mediodia(fecha: &str) -> DateTime<Utc> {
    dia(fecha).and_hms_opt(12, 0, 0).unwrap().and_utc()
}

#[test]
fn ideas_se_guardan_con_estado_y_fuentes() {
    let titulo = "Actualizaciones del launcher por Cloudflare";
    let respuesta = respuesta_ideas(&[idea_json(
        titulo,
        "enterrada",
        &["loader-demo"],
        "2026-02-03",
        ["conv:codex:s1#m1", "conv:codex:s1#m2", "conv:codex:s1#m2"],
    )]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(respuesta, 10)]);
    preparar_ideas(
        &taller,
        &[
            hecho_citando(TipoHecho::Idea, "2026-02-03", "Actualizaciones del launcher", &["loader-demo"], "conv:codex:s1#m1"),
            hecho_citando(TipoHecho::Idea, "2026-02-10", "Se dejó sin retomar", &["loader-demo"], "conv:codex:s1#m2"),
            hecho_citando(TipoHecho::Decision, "2026-02-04", "Un bucket público", &["loader-demo"], "conv:codex:s1#m3"),
        ],
    );

    // Las ideas salen antes que las decisiones del mismo grupo.
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 1, "{recibido:#?}");
    assert!(recibido[0].starts_with(instrucciones::IDEAS), "{}", recibido[0]);
    assert!(recibido[0].contains("loader-demo"), "{}", recibido[0]);
    assert!(
        recibido[0].contains("Actualizaciones del launcher") && recibido[0].contains("Se dejó sin retomar"),
        "{}",
        recibido[0]
    );
    // Las decisiones tienen su propio objetivo.
    assert!(!recibido[0].contains("Un bucket público"), "{}", recibido[0]);

    let ideas = taller.escriba.biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.len(), 1, "{ideas:#?}");
    let (idea, cuerpo) = &ideas[0];
    let id = id_idea("demo", "loader-demo", titulo);
    assert!(id.starts_with("I-") && id.len() == 10, "{id}");
    assert_eq!(idea.id, id);
    assert_eq!(idea.proyecto, "demo");
    assert_eq!(idea.titulo, titulo);
    assert_eq!(idea.estado, EstadoIdea::Enterrada);
    assert_eq!(idea.componentes, ["loader-demo"]);
    assert_eq!(idea.fecha, mediodia("2026-02-03"));
    assert_eq!(idea.actualizada, idea.fecha);
    assert_eq!(idea.origen, Origen::Reconstruido);
    assert_eq!(idea.fuentes, ["conv:codex:s1#m1", "conv:codex:s1#m2"]);
    assert!(!idea.revisada);
    assert_eq!(
        cuerpo.trim(),
        "## Qué es\n\nDistribuir las actualizaciones del launcher por un bucket [fuente: conv:codex:s1#m1].\n\n\
         ## Por qué se detuvo\n\nQuedó sin retomar [fuente: conv:codex:s1#m2].\n\n\
         ## Qué falta\n\nFalta elegir el servidor [fuente: conv:codex:s1#m2]."
    );

    let manifiesto = leer_manifiesto(&taller.datos, "demo", "ideas:loader-demo").unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, [id.clone()]);
    let consulta = Consulta {
        texto: "actualizaciones launcher".into(),
        proyecto: Some("demo".into()),
        tipo: None,
        agente: None,
        desde: None,
        hasta: None,
        limite: 10,
    };
    let encontradas = taller.escriba.indice.buscar(&consulta).unwrap();
    assert_eq!(encontradas.len(), 1, "{encontradas:#?}");
    assert_eq!(encontradas[0].id, id);
    assert_eq!(encontradas[0].tipo, TipoDoc::Idea);
    let indexada = taller.escriba.indice.obtener(&id).unwrap().unwrap();
    assert!(indexada.cuerpo.starts_with("Estado: enterrada"), "{}", indexada.cuerpo);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn idea_con_estado_invalido_se_corrige() {
    let hechos = [hecho_citando(TipoHecho::Idea, "2026-02-03", "Caché del motor", &["motor-demo"], "conv:codex:s1#m1")];
    let con_estado = |estado: &str| {
        respuesta_ideas(&[idea_json("Caché del motor", estado, &["motor-demo"], "2026-02-03", ["conv:codex:s1#m1"; 3])])
    };
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![(con_estado("pausada"), 10), (con_estado("abandonada"), 10)],
    );
    preparar_ideas(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    let error = error_de_correccion(&recibido[1]);
    assert!(error.contains("pausada"), "{}", recibido[1]);
    assert!(error.contains("hecha, a_medias, abandonada, enterrada"), "{}", recibido[1]);
    let ideas = taller.escriba.biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.len(), 1, "{ideas:#?}");
    assert_eq!(ideas[0].0.estado, EstadoIdea::Abandonada);

    // Si las dos respuestas traen un estado inválido, no se escribe nada y el trabajo falla.
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![(con_estado("pausada"), 10), (con_estado("pausada"), 10)],
    );
    preparar_ideas(&taller, &hechos);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 2);
    assert!(taller.escriba.biblioteca.listar_ideas("demo").unwrap().is_empty());
    assert!(leer_manifiesto(&taller.datos, "demo", "ideas:motor-demo").unwrap().is_none());
}

#[test]
fn decisiones_descartadas_se_guardan() {
    let titulo = "Servidor propio para las actualizaciones";
    let respuesta = respuesta_decisiones(&[decision_json(
        titulo,
        "descartada",
        &["motor-demo"],
        "2026-03-01",
        ["conv:codex:s1#m1", "conv:codex:s1#m2"],
    )]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(respuesta, 10)]);
    let descartada = |fecha: &str, titulo: &str, referencia: &str| Hecho {
        estado_decision: Some(EstadoDecision::Descartada),
        ..hecho_citando(TipoHecho::Decision, fecha, titulo, &["motor-demo"], referencia)
    };
    preparar_ideas(
        &taller,
        &[
            descartada("2026-03-01", "Servidor propio", "conv:codex:s1#m1"),
            descartada("2026-03-02", "Bucket público", "conv:codex:s1#m2"),
        ],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 1, "{recibido:#?}");
    assert!(recibido[0].starts_with(instrucciones::DECISIONES), "{}", recibido[0]);
    assert!(recibido[0].contains("motor-demo") && recibido[0].contains("Bucket público"), "{}", recibido[0]);
    // No hay hechos `idea`: su objetivo no existe y no se llamó al modelo para él.
    assert!(taller.escriba.biblioteca.listar_ideas("demo").unwrap().is_empty());

    let decisiones = taller.escriba.biblioteca.listar_decisiones("demo").unwrap();
    assert_eq!(decisiones.len(), 1, "{decisiones:#?}");
    let (decision, cuerpo) = &decisiones[0];
    let id = id_decision("demo", "motor-demo", titulo);
    assert!(id.starts_with("D-") && id.len() == 10, "{id}");
    assert_eq!(decision.id, id);
    assert_eq!(decision.proyecto, "demo");
    assert_eq!(decision.titulo, titulo);
    assert_eq!(decision.estado, EstadoDecision::Descartada);
    assert_eq!(decision.componentes, ["motor-demo"]);
    assert_eq!(decision.fecha, mediodia("2026-03-01"));
    assert_eq!(decision.actualizada, decision.fecha);
    assert_eq!(decision.origen, Origen::Reconstruido);
    assert_eq!(decision.fuentes, ["conv:codex:s1#m1", "conv:codex:s1#m2"]);
    assert!(!decision.revisada);
    assert_eq!(
        cuerpo.trim(),
        "Se descartó el servidor propio para el launcher [fuente: conv:codex:s1#m1].\n\n\
         Se prefirió un bucket público [fuente: conv:codex:s1#m2]."
    );

    let manifiesto = leer_manifiesto(&taller.datos, "demo", "decisiones:motor-demo").unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, [id.clone()]);
    let indexada = taller.escriba.indice.obtener(&id).unwrap().unwrap();
    assert_eq!(indexada.tipo, TipoDoc::Decision);
    assert!(indexada.cuerpo.starts_with("Estado: descartada"), "{}", indexada.cuerpo);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

/// Una idea de un intento anterior, tal como la dejaría el armado antes de cortarse.
fn idea_vieja(id: &str) -> Idea {
    Idea {
        id: id.to_owned(),
        proyecto: "demo".to_owned(),
        titulo: "Idea de un intento anterior".to_owned(),
        estado: EstadoIdea::AMedias,
        componentes: Vec::new(),
        fecha: mediodia("2026-01-03"),
        actualizada: mediodia("2026-01-03"),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m1".to_owned()],
        revisada: false,
    }
}

#[test]
fn ideas_reintentadas_no_duplican() {
    let respuesta = respuesta_ideas(&[idea_json(
        "Idea nueva",
        "a_medias",
        &["motor-demo"],
        "2026-02-03",
        ["conv:codex:s1#m1"; 3],
    )]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(respuesta, 10)]);
    preparar_ideas(
        &taller,
        &[hecho_citando(TipoHecho::Idea, "2026-02-03", "Idea nueva", &["motor-demo"], "conv:codex:s1#m1")],
    );
    // Un intento anterior alcanzó a escribir dos ideas y se cortó antes de cerrar el manifiesto:
    // una ya no existe en la respuesta nueva y la otra es la misma idea, con su cuerpo viejo.
    let objetivo = "ideas:motor-demo";
    let nuevo = id_idea("demo", "motor-demo", "Idea nueva");
    let viejo = id_idea("demo", "motor-demo", "Idea que ya no está");
    for id in [&viejo, &nuevo] {
        let idea = idea_vieja(id);
        let cuerpo = "Cuerpo viejo [fuente: conv:codex:s1#m1].";
        taller.escriba.biblioteca.guardar_idea(&idea, cuerpo, "guion").unwrap();
        taller.escriba.indice.indexar(&doc_de_idea(&idea, cuerpo)).unwrap();
    }
    let manifiesto = Manifiesto {
        objetivo: objetivo.to_owned(),
        estado: EstadoManifiesto::EnProgreso,
        escritos: vec![viejo.clone(), nuevo.clone()],
    };
    guardar_manifiesto(&taller.datos, "demo", &manifiesto).unwrap();
    assert_eq!(taller.escriba.biblioteca.listar_ideas("demo").unwrap().len(), 2);

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let ideas = taller.escriba.biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.len(), 1, "{ideas:#?}");
    assert_eq!(ideas[0].0.id, nuevo);
    assert_eq!(ideas[0].0.titulo, "Idea nueva");
    assert!(ideas[0].1.contains("## Qué falta"), "{}", ideas[0].1);
    assert!(taller.escriba.indice.obtener(&viejo).unwrap().is_none(), "{viejo} sigue en el índice");
    let indexada = taller.escriba.indice.obtener(&nuevo).unwrap().unwrap();
    assert!(indexada.cuerpo.contains("Falta elegir el servidor"), "{}", indexada.cuerpo);
    let manifiesto = leer_manifiesto(&taller.datos, "demo", objetivo).unwrap().unwrap();
    assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho);
    assert_eq!(manifiesto.escritos, [nuevo]);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn ideas_y_decisiones_ya_armadas_no_llaman_al_modelo() {
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], Vec::new());
    preparar_ideas(
        &taller,
        &[
            hecho_citando(TipoHecho::Idea, "2026-02-03", "Caché del motor", &["motor-demo"], "conv:codex:s1#m1"),
            hecho_citando(TipoHecho::Decision, "2026-02-04", "Lotes por fecha", &["motor-demo"], "conv:codex:s1#m2"),
        ],
    );
    // Un intento anterior terminó los dos objetivos pero el trabajo no llegó a cerrarse.
    marcar(
        &taller.datos,
        &["ideas:motor-demo".to_owned(), "decisiones:motor-demo".to_owned()],
        EstadoManifiesto::Hecho,
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert!(taller.proveedor.recibido().is_empty());
    assert!(taller.escriba.biblioteca.listar_ideas("demo").unwrap().is_empty());
    assert!(taller.escriba.biblioteca.listar_decisiones("demo").unwrap().is_empty());
    // Los dos trabajos terminaron: ninguno quedó pendiente de un reintento.
    assert_eq!(taller.escriba.indice.trabajos_pendientes().unwrap(), 0);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn ideas_con_titulos_repetidos_se_unen() {
    let primera = idea_json("Caché del motor", "a_medias", &["motor-demo"], "2026-02-03", ["conv:codex:s1#m1"; 3]);
    // El mismo título con otras mayúsculas y espacios es la misma idea: mismo id.
    let repetida = idea_json("  caché   DEL motor ", "hecha", &["motor-demo"], "2026-02-05", ["conv:codex:s1#m1"; 3]);
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![
            (respuesta_ideas(&[primera.clone(), repetida]), 10),
            (respuesta_ideas(&[primera]), 10),
        ],
    );
    preparar_ideas(
        &taller,
        &[hecho_citando(TipoHecho::Idea, "2026-02-03", "Caché del motor", &["motor-demo"], "conv:codex:s1#m1")],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    let error = error_de_correccion(&recibido[1]);
    assert!(error.contains("se repite") && error.contains("«Caché del motor»"), "{}", recibido[1]);
    let ideas = taller.escriba.biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.len(), 1, "{ideas:#?}");
    assert_eq!(ideas[0].0.estado, EstadoIdea::AMedias);
}

#[test]
fn ideas_del_mismo_grupo_con_el_mismo_titulo_se_reemplazan() {
    // Tres hechos de 70 000 caracteres no caben en una sola parte: el grupo se parte en
    // `ideas:motor-demo:1` y `ideas:motor-demo:2`.
    let largo = |fecha: &str, referencia: &str| Hecho {
        texto: format!("{} [fuente: {referencia}].", "relleno ".repeat(9_000)),
        ..hecho_citando(TipoHecho::Idea, fecha, "Idea larga", &["motor-demo"], referencia)
    };
    let primera = idea_json("Caché del motor", "a_medias", &["motor-demo"], "2026-02-03", ["conv:codex:s1#m1"; 3]);
    let segunda = idea_json("caché del MOTOR", "hecha", &["motor-demo"], "2026-02-20", ["conv:codex:s1#m3"; 3]);
    let taller = taller_con_proyecto(
        PROYECTO_ARMADO,
        &[(1, 3)],
        vec![(respuesta_ideas(&[primera]), 10), (respuesta_ideas(&[segunda]), 10)],
    );
    preparar_ideas(
        &taller,
        &[
            largo("2026-02-03", "conv:codex:s1#m1"),
            largo("2026-02-04", "conv:codex:s1#m2"),
            largo("2026-02-05", "conv:codex:s1#m3"),
        ],
    );

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 2);
    // El grupo del id no lleva el número de parte, así que las dos partes escriben la misma idea
    // y la segunda reemplaza a la primera.
    let id = id_idea("demo", "motor-demo", "Caché del motor");
    let ideas = taller.escriba.biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.len(), 1, "{ideas:#?}");
    assert_eq!(ideas[0].0.id, id);
    assert_eq!(ideas[0].0.estado, EstadoIdea::Hecha);
    assert_eq!(ideas[0].0.fuentes, ["conv:codex:s1#m3"]);
    for parte in ["ideas:motor-demo:1", "ideas:motor-demo:2"] {
        let manifiesto = leer_manifiesto(&taller.datos, "demo", parte).unwrap().unwrap();
        assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho, "{parte}");
        assert_eq!(manifiesto.escritos, [id.clone()], "{parte}");
    }
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn id_idea_e_id_decision_son_deterministas() {
    // FNV-1a de 32 bits de «demo:motor:caché del motor»: mayúsculas y espacios no cambian el id.
    let id = id_idea("demo", "motor", "Caché del motor");

    assert_eq!(id, "I-14b3f6f6");
    assert_eq!(id, id_idea("demo", "motor", "  CACHÉ   del\tmotor "));
    assert_eq!(id_decision("demo", "motor", "Caché del motor"), "D-14b3f6f6");
    // Cada dato del id cuenta, y la tilde también.
    assert_ne!(id, id_idea("otro", "motor", "Caché del motor"));
    assert_ne!(id, id_idea("demo", "interfaz", "Caché del motor"));
    assert_ne!(id, id_idea("demo", "motor", "Cache del motor"));
}

/// Corre el armado de ideas con una respuesta mala y después una buena, y devuelve el taller.
/// La idea del hecho es `Caché del motor` en `motor-demo`, que cita `m1`.
fn armar_ideas_corrigiendo(mala: String) -> Taller {
    let buena =
        respuesta_ideas(&[idea_json("Caché del motor", "a_medias", &["motor-demo"], "2026-02-03", ["conv:codex:s1#m1"; 3])]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(mala, 10), (buena, 10)]);
    preparar_ideas(
        &taller,
        &[hecho_citando(TipoHecho::Idea, "2026-02-03", "Caché del motor", &["motor-demo"], "conv:codex:s1#m1")],
    );
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    taller
}

/// Como `armar_ideas_corrigiendo`, con una decisión `Lotes por fecha` que cita `m1`.
fn armar_decisiones_corrigiendo(mala: String) -> Taller {
    let buena = respuesta_decisiones(&[decision_json(
        "Lotes por fecha",
        "vigente",
        &["motor-demo"],
        "2026-02-03",
        ["conv:codex:s1#m1"; 2],
    )]);
    let taller = taller_con_proyecto(PROYECTO_ARMADO, &[(1, 3)], vec![(mala, 10), (buena, 10)]);
    preparar_ideas(
        &taller,
        &[hecho_citando(TipoHecho::Decision, "2026-02-03", "Lotes por fecha", &["motor-demo"], "conv:codex:s1#m1")],
    );
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    taller
}

#[test]
fn ideas_invalidas_piden_correccion() {
    let base = idea_json("Caché del motor", "a_medias", &["motor-demo"], "2026-02-03", ["conv:codex:s1#m1"; 3]);
    let con = |campo: &str, valor: Value| {
        let mut idea = base.clone();
        idea[campo] = valor;
        respuesta_ideas(&[idea])
    };
    let casos = [
        (con("que_falta", json!("Falta elegir el servidor.")), "que_falta"),
        (con("que_falta", json!("Nada.")), "no incluye una fuente válida"),
        (con("que_falta", json!("Nada (deducción).")), "no cita ninguna referencia"),
        (con("que_es", json!("")), "no cita ninguna referencia"),
        (con("por_que_se_detuvo", json!("Se detuvo [fuente: conv:codex:otra#m1].")), "conv:codex:otra#m1"),
        (con("que_es", json!("```\ncodigo\n```")), "bloques de código"),
        (con("componentes", json!(["motor-demo", "cargador"])), "cargador"),
        (con("componentes", json!(["cargador"])), "motor-demo, loader-demo"),
        (con("fecha", json!("2026-13-40")), "fecha inválida"),
        (con("titulo", json!("Dos\nlíneas")), "una sola línea"),
        (con("titulo", json!("Con cita [fuente: conv:codex:s1#m1]")), "marcas de cita"),
        (con("titulo", json!("x".repeat(121))), "120 caracteres"),
        (respuesta_ideas(&[]), "ningún elemento"),
        (
            respuesta_ideas(&(0..81).map(|n| idea_json(&format!("Idea {n}"), "hecha", &[], "2026-02-03", ["conv:codex:s1#m1"; 3])).collect::<Vec<_>>()),
            "el máximo es 80",
        ),
        ("esto no es JSON".to_owned(), "JSON de ideas"),
    ];
    for (mala, fragmento) in casos {
        let taller = armar_ideas_corrigiendo(mala.clone());

        let recibido = taller.proveedor.recibido();
        assert_eq!(recibido.len(), 2, "{fragmento}: {recibido:#?}");
        assert!(error_de_correccion(&recibido[1]).contains(fragmento), "{fragmento}: {}", recibido[1]);
        assert_eq!(taller.escriba.biblioteca.listar_ideas("demo").unwrap().len(), 1, "{fragmento}");
    }
}

#[test]
fn decisiones_invalidas_piden_correccion() {
    let base = decision_json("Lotes por fecha", "vigente", &["motor-demo"], "2026-02-03", ["conv:codex:s1#m1"; 2]);
    let con = |campo: &str, valor: Value| {
        let mut decision = base.clone();
        decision[campo] = valor;
        respuesta_decisiones(&[decision])
    };
    let casos = [
        (con("estado", json!("pausada")), "vigente, descartada"),
        (con("texto", json!("Sin cita.")), "no incluye una fuente válida"),
        (con("texto", json!("Solo una deducción (deducción).")), "no cita ninguna referencia"),
        (con("texto", json!("Cita ajena [fuente: conv:codex:otra#m1].")), "conv:codex:otra#m1"),
        (con("componentes", json!(["cargador"])), "motor-demo, loader-demo"),
        (con("fecha", json!("ayer")), "fecha inválida"),
        (con("titulo", json!("")), "está vacío"),
        (respuesta_decisiones(&[]), "ningún elemento"),
        ("[]".to_owned(), "JSON de decisiones"),
    ];
    for (mala, fragmento) in casos {
        let taller = armar_decisiones_corrigiendo(mala.clone());

        let recibido = taller.proveedor.recibido();
        assert_eq!(recibido.len(), 2, "{fragmento}: {recibido:#?}");
        assert!(error_de_correccion(&recibido[1]).contains(fragmento), "{fragmento}: {}", recibido[1]);
        assert_eq!(taller.escriba.biblioteca.listar_decisiones("demo").unwrap().len(), 1, "{fragmento}");
    }
}

/// Las respuestas, en orden, con las que una reconstrucción de un lote y un componente termina
/// sin errores: la lectura, la página del componente, la ficha, un mes de la línea, las ideas y
/// las decisiones.
fn guion_de_reconstruccion_completa() -> Vec<String> {
    let referencia = |n: u32| format!("conv:codex:s1#m{n}");
    let hecho_leido = |fecha: &str, tipo: &str, titulo: &str, componentes: &[&str], cita: u32, estado_idea: Value, estado_decision: Value| {
        json!({
            "fecha": fecha,
            "tipo": tipo,
            "titulo": titulo,
            "texto": format!("{titulo} [fuente: {}].", referencia(cita)),
            "componentes": componentes,
            "estado_idea": estado_idea,
            "estado_decision": estado_decision
        })
    };
    let lectura = json!({"hechos": [
        hecho_leido("2026-01-10", "cambio", "Motor nuevo", &["motor"], 1, Value::Null, Value::Null),
        hecho_leido("2026-01-12", "idea", "Caché del motor", &["motor"], 2, json!("a_medias"), Value::Null),
        hecho_leido("2026-01-15", "decision", "Turnos por lotes", &["motor"], 2, Value::Null, json!("vigente")),
        hecho_leido("2026-01-20", "estado", "Motor estable", &[], 3, Value::Null, Value::Null),
    ]})
    .to_string();
    let pagina = pagina_citando([&referencia(1), &referencia(2), &referencia(2)]);
    let linea = respuesta_linea(&[("2026-01-10", "Motor de turnos", "Se agregó el motor [fuente: conv:codex:s1#m1].")]);
    let ideas = respuesta_ideas(&[idea_json("Caché del motor", "a_medias", &["motor"], "2026-01-12", [&referencia(2); 3])]);
    let decisiones = respuesta_decisiones(&[decision_json(
        "Turnos por lotes",
        "vigente",
        &["motor"],
        "2026-01-15",
        [&referencia(2); 2],
    )]);
    // Un lote, un componente, la ficha, un mes, un grupo de ideas y uno de decisiones.
    vec![lectura, pagina, FICHA_VALIDA.to_owned(), linea, ideas, decisiones]
}

#[test]
fn reconstruccion_completa_marca_el_plan_terminado() {
    let guion = guion_de_reconstruccion_completa();
    let taller = taller(&[(1, 3)], guion.into_iter().map(|texto| (texto, 10)).collect());
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    assert_eq!(aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap(), 1);

    // Lectura, componente, ficha, línea e ideas: las decisiones siguen pendientes.
    for _ in 0..5 {
        assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    }
    assert_eq!(cargar_plan(datos, "demo").unwrap().unwrap().terminado, None);
    assert!(
        progreso(indice, datos, "demo").unwrap().unwrap().contains("armado 4/5 objetivos"),
        "{:?}",
        progreso(indice, datos, "demo")
    );
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert!(!taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert_eq!(taller.proveedor.recibido().len(), 6);
    assert!(indice.trabajos_con_error(None).unwrap().is_empty());
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some("Reconstrucción demo: terminada")
    );
    for objetivo in ["componente:motor", "ficha", "linea:2026-01", "ideas:motor", "decisiones:motor"] {
        let manifiesto = leer_manifiesto(datos, "demo", objetivo).unwrap().unwrap();
        assert_eq!(manifiesto.estado, EstadoManifiesto::Hecho, "{objetivo}");
    }
    let id_de_idea = id_idea("demo", "motor", "Caché del motor");
    let ideas = taller.escriba.biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.iter().map(|(idea, _)| idea.id.as_str()).collect::<Vec<_>>(), [id_de_idea.as_str()]);
    let decisiones = taller.escriba.biblioteca.listar_decisiones("demo").unwrap();
    let id_de_decision = id_decision("demo", "motor", "Turnos por lotes");
    assert_eq!(
        decisiones.iter().map(|(decision, _)| decision.id.as_str()).collect::<Vec<_>>(),
        [id_de_decision.as_str()]
    );
    assert!(indice.obtener(&id_de_idea).unwrap().is_some());
    assert!(indice.obtener(&id_de_decision).unwrap().is_some());
    // Con el plan terminado no queda nada por encolar.
    assert_eq!(avanzar(indice, &taller.proyecto, datos).unwrap(), 0);
}

#[test]
fn rehacer_borra_lo_reconstruido_y_conserva_lo_revisado_y_las_actas() {
    let taller = taller(
        &[(1, 3)],
        guion_de_reconstruccion_completa().into_iter().map(|texto| (texto, 10)).collect(),
    );
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    let biblioteca = &taller.escriba.biblioteca;
    aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap();
    while taller.escriba.procesar_siguiente(Utc::now()).unwrap() {}
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());

    // Lo que se conserva: un cambio de acta, y una idea que el usuario ya revisó.
    let mut de_acta = cambio_reconstruido("C-acta", Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap());
    de_acta.origen = Origen::Acta;
    de_acta.titulo = "Cambio de acta".to_owned();
    let cuerpo_acta = "De acta [fuente: acta:A-1].";
    biblioteca.guardar_cambio(&de_acta, cuerpo_acta, "guion").unwrap();
    indice.indexar(&doc_de_cambio(&de_acta, cuerpo_acta)).unwrap();
    let mut revisada = idea_vieja("I-revisada");
    revisada.titulo = "Idea revisada".to_owned();
    revisada.revisada = true;
    let cuerpo_revisada = "Revisada [fuente: conv:codex:s1#m1].";
    biblioteca.guardar_idea(&revisada, cuerpo_revisada, "guion").unwrap();
    indice.indexar(&doc_de_idea(&revisada, cuerpo_revisada)).unwrap();

    // Lo que se borra: otra idea y otro cambio reconstruidos, sin revisar.
    let mut vieja = idea_vieja("I-vieja");
    vieja.titulo = "Idea vieja".to_owned();
    let cuerpo_vieja = "Vieja [fuente: conv:codex:s1#m1].";
    biblioteca.guardar_idea(&vieja, cuerpo_vieja, "guion").unwrap();
    indice.indexar(&doc_de_idea(&vieja, cuerpo_vieja)).unwrap();
    let cambio_viejo = cambio_reconstruido("C-viejo", Utc.with_ymd_and_hms(2026, 1, 11, 12, 0, 0).unwrap());
    let cuerpo_cambio_viejo = "Cambio viejo [fuente: conv:codex:s1#m1].";
    biblioteca.guardar_cambio(&cambio_viejo, cuerpo_cambio_viejo, "guion").unwrap();
    indice.indexar(&doc_de_cambio(&cambio_viejo, cuerpo_cambio_viejo)).unwrap();

    // Un trabajo pendiente de la corrida anterior no debe ejecutarse después.
    indice.encolar(TipoTrabajo::ReconstruirArmado, "demo", "ideas:viejo").unwrap();

    let rehecho = taller.escriba.rehacer_reconstruccion(&taller.proyecto).unwrap();
    assert_eq!(
        rehecho,
        alejandria::escriba::Rehecho {
            cambios: 2,
            ideas: 2,
            decisiones: 1,
            componentes: 1,
            ficha: true,
        }
    );

    // Queda solo lo conservado, en la biblioteca y en el índice.
    let cambios: Vec<String> = biblioteca
        .listar_cambios("demo")
        .unwrap()
        .into_iter()
        .map(|(cambio, _)| cambio.id)
        .collect();
    assert_eq!(cambios, ["C-acta"]);
    let ideas: Vec<String> = biblioteca
        .listar_ideas("demo")
        .unwrap()
        .into_iter()
        .map(|(idea, _)| idea.id)
        .collect();
    assert_eq!(ideas, ["I-revisada"]);
    assert!(biblioteca.listar_decisiones("demo").unwrap().is_empty());
    assert!(biblioteca.listar_componentes("demo").unwrap().is_empty());
    assert!(biblioteca.leer_ficha("demo").unwrap().is_none());
    let borrados = ["I-vieja", "C-viejo", "COMP:demo:motor", "FICHA:demo"];
    for id in borrados {
        assert!(indice.obtener(id).unwrap().is_none(), "{id} sigue en el índice");
    }
    assert!(indice.obtener("C-acta").unwrap().is_some());
    assert!(indice.obtener("I-revisada").unwrap().is_some());
    assert!(!carpeta(datos, "demo").exists());
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);

    // Estimar y correr de nuevo no duplica nada: la idea vieja ya no está y la nueva ocupa su lugar.
    estimar(indice, biblioteca.raiz(), &taller.proyecto, datos, Utc::now()).unwrap();
    taller.proveedor.agregar(
        guion_de_reconstruccion_completa().into_iter().map(|texto| (texto, 10)).collect::<Vec<_>>(),
    );
    aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap();
    while taller.escriba.procesar_siguiente(Utc::now()).unwrap() {}
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());
    let ideas = biblioteca.listar_ideas("demo").unwrap();
    assert_eq!(ideas.len(), 2, "{ideas:#?}");
    assert!(ideas.iter().any(|(idea, _)| idea.id == "I-revisada"));
    assert!(ideas.iter().any(|(idea, _)| idea.id == id_idea("demo", "motor", "Caché del motor")));
    assert_eq!(biblioteca.listar_decisiones("demo").unwrap().len(), 1);
    assert_eq!(biblioteca.listar_cambios("demo").unwrap().len(), 2);
    assert!(indice.obtener("I-vieja").unwrap().is_none());
    assert!(indice.trabajos_con_error(None).unwrap().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Recuperación: avance en el arranque y el barrido, fallos que se repiten y fuentes que faltan
// ---------------------------------------------------------------------------------------------

#[test]
fn avanzar_reconstrucciones_reencola_un_plan_detenido() {
    let mut taller = taller(&[(1, 3)], Vec::new());
    // Un proyecto con el plan dañado va antes que `demo`: su error se anota y se sigue.
    taller.escriba.proyectos.push(proyecto("nombre = \"Antes\"\nslug = \"antes\"\n"));
    fs::create_dir_all(carpeta(&taller.datos, "antes")).unwrap();
    fs::write(carpeta(&taller.datos, "antes").join("plan.json"), "{ dañado").unwrap();
    let indice = &taller.escriba.indice;
    assert_eq!(aprobar(indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap(), 1);

    // El trabajo pendiente desaparece: nada lo volvería a encolar.
    rusqlite::Connection::open(taller.datos.join("indice.db"))
        .unwrap()
        .execute("DELETE FROM trabajos", [])
        .unwrap();
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);

    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 1);
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 0);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 1);

    // El último trabajo de la lectura termina sin que corra `avanzar` (el servidor se detuvo justo
    // después, por ejemplo): la fase siguiente no se encola sola.
    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(trabajo.objetivo, "L0001");
    guardar_hechos(&taller.datos, "demo", "L0001", &[hecho(TipoHecho::Cambio, "2026-01-10", "Motor nuevo", &["motor"])])
        .unwrap();
    let sin_uso = Uso { tokens_entrada: 0, tokens_salida: 0, costo_usd: None };
    indice.terminar_trabajo(trabajo.id, &sin_uso).unwrap();
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);

    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 1);
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 0);
    assert_eq!(tomar_objetivos(indice), ["componente:motor"]);
}

/// El error de validación de un prompt de corrección: lo que sigue a «no pasó la validación».
/// Las comprobaciones lo miran a él y no al prompt entero, porque la corrección también repite
/// la respuesta anterior, que suele contener lo mismo que el error señala.
fn error_de_correccion(prompt: &str) -> &str {
    prompt.rsplit_once("no pasó la validación").expect("falta el error de validación").1
}

/// Una página de componente a la que le faltan secciones: nunca pasa la validación.
const PAGINA_INCOMPLETA: &str = "## Qué es\n\nMotor de turnos [fuente: conv:codex:s1#m3].\n";

#[test]
fn una_validacion_que_siempre_falla_se_omite_y_el_plan_sigue() {
    let invalida = respuesta_citando("conv:codex:otra#m1");
    let linea = respuesta_linea(&[("2026-01-01", "Motor nuevo", "Se agregó el motor [fuente: conv:codex:s1#m3].")]);
    let guion = [
        // L0001, primer intento: la respuesta y su corrección.
        invalida.clone(),
        invalida.clone(),
        // L0002.
        respuesta_citando("conv:codex:s1#m3"),
        // L0001, único reintento.
        invalida.clone(),
        invalida,
        // componente:motor, primer intento y único reintento.
        PAGINA_INCOMPLETA.to_owned(),
        PAGINA_INCOMPLETA.to_owned(),
        PAGINA_INCOMPLETA.to_owned(),
        PAGINA_INCOMPLETA.to_owned(),
        // linea:2026-01 (la ficha, sin páginas ni hechos de estado, no llama al modelo).
        linea,
    ];
    let taller = taller(&[(1, 2), (3, 3)], guion.into_iter().map(|texto| (texto, 10)).collect());
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    assert_eq!(aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap(), 2);
    let inicio = Utc::now();

    // L0001 falla y espera su reintento; L0002 se lee entre medio.
    assert!(taller.escriba.procesar_siguiente(inicio).unwrap());
    assert!(taller.escriba.procesar_siguiente(inicio).unwrap());
    assert!(!taller.escriba.procesar_siguiente(inicio).unwrap());
    assert!(indice.trabajos_con_error(Some("demo")).unwrap().is_empty());
    // El segundo fallo de validación lo deja en error definitivo: cuatro llamadas en total.
    let reintento = inicio + Duration::minutes(2);
    assert!(taller.escriba.procesar_siguiente(reintento).unwrap());

    assert_eq!(taller.proveedor.recibido().len(), 5);
    let errores = indice.trabajos_con_error(Some("demo")).unwrap();
    assert_eq!(errores.len(), 1, "{errores:#?}");
    assert_eq!((errores[0].0.objetivo.as_str(), errores[0].0.intentos), ("L0001", 2));
    assert!(errores[0].1.contains("no pasó la validación tras dos intentos"), "{}", errores[0].1);
    let conexion = rusqlite::Connection::open(datos.join("indice.db")).unwrap();
    let proximo: Option<String> = conexion
        .query_row("SELECT proximo_intento FROM trabajos WHERE objetivo = 'L0001'", [], |fila| fila.get(0))
        .unwrap();
    assert_eq!(proximo, None);
    // El lote omitido no impide el armado.
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some(
            "Reconstrucción demo: lectura 1/2 lotes, armado 0/1 objetivos, tokens 50 de 1000000; \
             omitidos: 1 lote (L0001). Para reintentarlos: alejandria reintentar <id>"
        )
    );

    // El componente falla igual y se omite: la ficha y la línea siguen, y el plan termina.
    assert!(taller.escriba.procesar_siguiente(reintento).unwrap());
    assert!(!taller.escriba.procesar_siguiente(reintento).unwrap());
    let otro_reintento = reintento + Duration::minutes(2);
    for _ in 0..3 {
        assert!(taller.escriba.procesar_siguiente(otro_reintento).unwrap());
    }
    assert!(!taller.escriba.procesar_siguiente(otro_reintento + Duration::days(1)).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 10, "{recibido:#?}");
    assert!(recibido[9].starts_with(instrucciones::LINEA), "{}", recibido[9]);
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());
    assert!(leer_manifiesto(datos, "demo", "componente:motor").unwrap().is_none());
    assert_eq!(leer_manifiesto(datos, "demo", "ficha").unwrap().unwrap().estado, EstadoManifiesto::Hecho);
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some(
            "Reconstrucción demo: terminada, con 2 omitidos: 1 lote y 1 objetivo (L0001, componente:motor). \
             Para reintentarlos: alejandria reintentar <id>"
        )
    );
}

#[test]
fn un_fallo_por_presupuesto_no_se_omite() {
    let taller = taller(&[(1, 2), (3, 3)], vec![(respuesta_citando("conv:codex:s1#m1"), 150)]);
    let indice = &taller.escriba.indice;
    aprobar(indice, &taller.proyecto, &taller.datos, 100, Utc::now()).unwrap();

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    // L0002 se detuvo por presupuesto: sigue bloqueando el armado, sin contar como omitido.
    assert_eq!(indice.trabajos_con_error(Some("demo")).unwrap()[0].1, PRESUPUESTO_AGOTADO);
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 0);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);
    assert_eq!(
        progreso(indice, &taller.datos, "demo").unwrap().as_deref(),
        Some("Reconstrucción demo: lectura 1/2 lotes, armado 0/0 objetivos, tokens 150 de 100")
    );
}

/// Procesa seis veces el trabajo vivo, con dos horas entre una y otra (más que la espera más
/// larga entre reintentos). Un proveedor que falla siempre agota así sus seis intentos. Devuelve
/// la hora a la que quedó el reloj.
fn agotar_reintentos(taller: &Taller) -> DateTime<Utc> {
    let mut ahora = Utc::now();
    for _ in 0..6 {
        assert!(taller.escriba.procesar_siguiente(ahora).unwrap());
        ahora += Duration::hours(2);
    }
    ahora
}

#[test]
fn un_error_del_proveedor_en_el_armado_detiene_el_plan_hasta_reintentar() {
    let mut guion = guion_de_reconstruccion_completa();
    let lectura = guion.remove(0);
    // Solo la lectura tiene respuesta: después, el guion se agota y cada llamada falla con un
    // error que no viene de la respuesta del modelo (como una sesión vencida del CLI).
    let taller = taller(&[(1, 3)], vec![(lectura, 10)]);
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    assert_eq!(aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap(), 1);
    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let ahora = agotar_reintentos(&taller);

    // El componente agotó sus seis intentos y no quedó omitido: la fase siguiente no arranca.
    let errores = indice.trabajos_con_error(Some("demo")).unwrap();
    assert_eq!(errores.len(), 1, "{errores:#?}");
    assert_eq!((errores[0].0.objetivo.as_str(), errores[0].0.intentos), ("componente:motor", 6));
    assert!(!errores[0].1.contains(FALLO_VALIDACION), "{}", errores[0].1);
    assert_eq!(taller.proveedor.recibido().len(), 7);
    assert!(!taller.escriba.procesar_siguiente(ahora).unwrap());
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 0);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);
    assert_eq!(cargar_plan(datos, "demo").unwrap().unwrap().terminado, None);
    assert!(leer_manifiesto(datos, "demo", "ficha").unwrap().is_none());
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some(
            "Reconstrucción demo: lectura 1/1 lotes, armado 0/1 objetivos, tokens 10 de 1000000; \
             detenida por 1 trabajo en error: alejandria reintentar --todos"
        )
    );

    // Con el proveedor de vuelta, `reintentar` reabre el trabajo y el plan sigue hasta el final.
    assert_eq!(indice.reintentar_trabajos(None).unwrap(), 1);
    taller.proveedor.agregar(guion.into_iter().map(|texto| (texto, 10)));
    // Componente, ficha, línea, ideas y decisiones.
    for _ in 0..5 {
        assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    }
    assert!(!taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert!(indice.trabajos_con_error(None).unwrap().is_empty());
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());
    assert_eq!(progreso(indice, datos, "demo").unwrap().as_deref(), Some("Reconstrucción demo: terminada"));
}

#[test]
fn un_error_del_proveedor_en_la_lectura_detiene_el_plan_hasta_reintentar() {
    let taller = taller(&[(1, 3)], Vec::new());
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    assert_eq!(aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap(), 1);

    let ahora = agotar_reintentos(&taller);

    let errores = indice.trabajos_con_error(Some("demo")).unwrap();
    assert_eq!(errores.len(), 1, "{errores:#?}");
    assert_eq!((errores[0].0.objetivo.as_str(), errores[0].0.intentos), ("L0001", 6));
    assert!(!taller.escriba.procesar_siguiente(ahora).unwrap());
    assert_eq!(taller.escriba.avanzar_reconstrucciones().unwrap(), 0);
    assert_eq!(indice.trabajos_pendientes().unwrap(), 0);
    assert_eq!(cargar_plan(datos, "demo").unwrap().unwrap().terminado, None);
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some(
            "Reconstrucción demo: lectura 0/1 lotes, armado 0/0 objetivos, tokens 0 de 1000000; \
             detenida por 1 trabajo en error: alejandria reintentar --todos"
        )
    );

    assert_eq!(indice.reintentar_trabajos(None).unwrap(), 1);
    taller.proveedor.agregar(guion_de_reconstruccion_completa().into_iter().map(|texto| (texto, 10)));
    // Lectura, componente, ficha, línea, ideas y decisiones.
    for _ in 0..6 {
        assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    }
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());
    assert_eq!(progreso(indice, datos, "demo").unwrap().as_deref(), Some("Reconstrucción demo: terminada"));
}

#[test]
fn solo_la_validacion_se_omite_y_la_linea_distingue_lo_detenido() {
    let taller = taller(&[(1, 1), (2, 2), (3, 3)], Vec::new());
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    assert_eq!(aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap(), 3);

    // Un error por lote: de validación, del proveedor y de presupuesto.
    let validacion = format!("leer lote L0001: {FALLO_VALIDACION}: falta una cita");
    let errores = [
        ("L0001", validacion.as_str()),
        ("L0002", "el CLI de claude terminó con error: sesión vencida"),
        ("L0003", PRESUPUESTO_AGOTADO),
    ];
    while let Some(trabajo) = indice.tomar_trabajo(Utc::now()).unwrap() {
        let (_, error) = errores.iter().find(|(objetivo, _)| *objetivo == trabajo.objetivo).unwrap();
        indice.fallar_trabajo(trabajo.id, error, None).unwrap();
    }

    // L0001 se omite; L0002 y L0003 siguen bloqueando la lectura.
    assert_eq!(avanzar(indice, &taller.proyecto, datos).unwrap(), 0);
    assert_eq!(cargar_plan(datos, "demo").unwrap().unwrap().terminado, None);
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some(
            "Reconstrucción demo: lectura 0/3 lotes, armado 0/0 objetivos, tokens 0 de 1000000; \
             omitidos: 1 lote (L0001). Para reintentarlos: alejandria reintentar <id>; \
             detenida por 1 trabajo en error: alejandria reintentar --todos"
        )
    );

    // Sin el error del proveedor, solo queda el del presupuesto: no se omite ni se dice detenida.
    assert_eq!(indice.reintentar_trabajos(Some("L0002")).unwrap(), 1);
    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(trabajo.objetivo, "L0002");
    guardar_hechos(datos, "demo", "L0002", &[hecho(TipoHecho::Cambio, "2026-01-10", "Motor nuevo", &["motor"])])
        .unwrap();
    indice.terminar_trabajo(trabajo.id, &Uso { tokens_entrada: 0, tokens_salida: 0, costo_usd: None }).unwrap();
    assert_eq!(
        progreso(indice, datos, "demo").unwrap().as_deref(),
        Some(
            "Reconstrucción demo: lectura 1/3 lotes, armado 0/0 objetivos, tokens 0 de 1000000; \
             omitidos: 1 lote (L0001). Para reintentarlos: alejandria reintentar <id>"
        )
    );
}

#[test]
fn la_correccion_muestra_la_respuesta_anterior_filtrada_y_recortada() {
    let anterior = respuesta_citando("conv:codex:otra#m1");
    let taller = taller(&[(1, 3)], vec![(anterior.clone(), 10), (respuesta_citando("conv:codex:s1#m2"), 10)]);
    aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap();

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    // La corrección va después del prompt original: primero la respuesta anterior, después el error.
    let correccion = recibido[1].strip_prefix(recibido[0].as_str()).expect("la corrección extiende el prompt");
    let respuesta = correccion.find(&anterior).expect("falta la respuesta anterior");
    let error = correccion.find("no pasó la validación").expect("falta el error");
    assert!(respuesta < error, "{correccion}");
    assert!(!correccion.contains("recortada"), "{correccion}");

    // Una respuesta larga con un secreto llega filtrada y recortada, y se dice que está recortada.
    let larga = format!("{CANARIO_GITHUB} {}", "y".repeat(LIMITE_RESPUESTA_CORRECCION + 1_000));
    let taller = self::taller(&[(1, 3)], vec![(larga, 10), (respuesta_citando("conv:codex:s1#m2"), 10)]);
    aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap();

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    let correccion = recibido[1].strip_prefix(recibido[0].as_str()).unwrap();
    assert!(!correccion.contains(CANARIO_GITHUB), "{correccion}");
    assert!(correccion.contains("[secreto eliminado"), "{correccion}");
    assert!(correccion.contains(&"y".repeat(LIMITE_RESPUESTA_CORRECCION - 100)), "falta el inicio de la respuesta");
    assert!(!correccion.contains(&"y".repeat(LIMITE_RESPUESTA_CORRECCION)), "la respuesta no se recortó");
    assert!(correccion.contains("recortada"), "{correccion}");
}

/// Una fuente de conversación de un solo mensaje cuya copia no existe.
fn conversacion_borrada() -> Fuente {
    Fuente {
        desde: Some(1),
        hasta: Some(1),
        ..fuente(TipoFuente::Conversacion, "conv:codex:borrada", 100)
    }
}

/// Un documento que ya no está en el índice.
fn documento_borrado() -> Fuente {
    Fuente {
        recorte: Some(30_000),
        ..fuente(TipoFuente::Documento, "doc:d:/demo/docs/borrado.md", 100)
    }
}

#[test]
fn un_lote_con_una_fuente_borrada_se_lee_con_las_demas() {
    let taller = taller(
        &[(1, 3)],
        vec![(respuesta_citando("conv:codex:borrada#m1"), 10), (respuesta_citando("conv:codex:s1#m2"), 10)],
    );
    let mut plan = cargar_plan(&taller.datos, "demo").unwrap().unwrap();
    plan.lotes[0].fuentes.extend([conversacion_borrada(), documento_borrado()]);
    guardar_plan(&taller.datos, &plan).unwrap();
    aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap();

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "{recibido:#?}");
    assert!(recibido[0].contains("mensaje-dos"), "{}", recibido[0]);
    assert!(recibido[0].contains("fuente no disponible: conv:codex:borrada\n"), "{}", recibido[0]);
    assert!(recibido[0].contains("fuente no disponible: doc:d:/demo/docs/borrado.md"), "{}", recibido[0]);
    // La que falta no se puede citar: la corrección la rechaza.
    assert!(error_de_correccion(&recibido[1]).contains("conv:codex:borrada#m1"), "{}", recibido[1]);
    let hechos = cargar_hechos(&taller.datos, "demo").unwrap();
    assert_eq!(hechos[0].fuentes, ["conv:codex:s1#m2"]);
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());

    // Si faltan todas, el lote falla sin llamar al modelo.
    let taller = self::taller(&[(1, 3)], Vec::new());
    let mut plan = cargar_plan(&taller.datos, "demo").unwrap().unwrap();
    plan.lotes[0].fuentes = vec![conversacion_borrada(), documento_borrado()];
    guardar_plan(&taller.datos, &plan).unwrap();
    aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 1_000_000, Utc::now()).unwrap();

    assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert!(taller.proveedor.recibido().is_empty());
    assert!(!ruta_hechos(&taller.datos, "L0001").exists());
    let error: String = rusqlite::Connection::open(taller.datos.join("indice.db"))
        .unwrap()
        .query_row("SELECT error FROM trabajos WHERE objetivo = 'L0001'", [], |fila| fila.get(0))
        .unwrap();
    assert!(error.contains("ninguna fuente"), "{error}");
}

#[test]
fn materializar_reconoce_las_fuentes_que_ya_no_existen() {
    let entorno = entorno();
    let repo = entorno.raiz.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_prueba(&repo, &["init", "-q", "-b", "main"], "2026-01-01T10:00:00+00:00");
    commits_numerados(&repo, 1..=2);
    let proyecto = proyecto_git(&[&repo]);
    let contexto = Contexto {
        indice: &entorno.indice,
        biblioteca: &entorno.biblioteca,
        proyecto: &proyecto,
    };
    let clave_repo = format!("commits:{}", repo.to_string_lossy().replace('\\', "/"));
    let commits_fuera = Fuente {
        desde: Some(2),
        hasta: Some(5),
        ..fuente(TipoFuente::Commits, &clave_repo, 100)
    };
    let repo_borrado = Fuente {
        desde: Some(1),
        hasta: Some(1),
        ..fuente(TipoFuente::Commits, &format!("{clave_repo}-borrado"), 100)
    };
    let miembro_de_zip = Fuente {
        recorte: Some(30_000),
        ..fuente(TipoFuente::Documento, "doc:d:/demo/handoffs/a.zip!notas.md", 100)
    };

    for faltante in [conversacion_borrada(), documento_borrado(), miembro_de_zip, commits_fuera, repo_borrado] {
        let error = materializar(&faltante, &contexto).unwrap_err();
        assert!(error.is::<FuenteNoDisponible>(), "{}: {error:#}", faltante.clave);
    }
    // Un rango que sí resuelve se sigue leyendo.
    let commits = Fuente {
        desde: Some(1),
        hasta: Some(2),
        ..fuente(TipoFuente::Commits, &clave_repo, 100)
    };
    assert_eq!(materializar(&commits, &contexto).unwrap().1.len(), 2);
}

/// La primera referencia que el material de `fuente` le da al modelo.
fn primera_referencia(fuente: &Fuente) -> String {
    match fuente.tipo {
        TipoFuente::Conversacion => format!("{}#m{}", fuente.clave, fuente.desde.unwrap()),
        TipoFuente::Documento => fuente.clave.clone(),
        TipoFuente::Commits => panic!("esta prueba no tiene commits"),
    }
}

#[test]
fn la_estimacion_cubre_cada_prompt_de_lectura() {
    // Conversaciones de muchos mensajes cortos, con ids largos: la referencia de cada mensaje pesa
    // más que su texto.
    let mensajes: Vec<String> = (1..=1_500).map(|n| format!("ok {n}")).collect();
    let taller = taller(&[(1, 3)], Vec::new());
    let biblioteca = taller.escriba.biblioteca.raiz();
    copia(biblioteca, "claude_code", &format!("sesion-{}", "larga-".repeat(10)), &mensajes);
    copia(biblioteca, "codex", &format!("rollout-2026-01-01T00-00-00-{}", "abcdef".repeat(6)), &mensajes);
    taller.escriba.indice.indexar(&documento("D:/demo/docs/guia.md", "g".repeat(40_000))).unwrap();
    let plan = estimar(&taller.escriba.indice, biblioteca, &taller.proyecto, &taller.datos, Utc::now()).unwrap();
    assert!(plan.lotes.len() >= 2, "{:#?}", plan.estimacion);
    taller.proveedor.respuestas.lock().unwrap().extend(
        plan.lotes.iter().map(|lote| (respuesta_citando(&primera_referencia(&lote.fuentes[0])), 10)),
    );
    aprobar(&taller.escriba.indice, &taller.proyecto, &taller.datos, 100_000_000, Utc::now()).unwrap();

    for _ in &plan.lotes {
        assert!(taller.escriba.procesar_siguiente(Utc::now()).unwrap());
    }

    let recibido = taller.proveedor.recibido();
    assert_eq!(recibido.len(), plan.lotes.len(), "hubo correcciones");
    let sobrecosto = sobrecosto_lectura(&taller.proyecto);
    for (lote, prompt) in plan.lotes.iter().zip(&recibido) {
        let largo = prompt.chars().count();
        assert!(largo <= lote.caracteres + sobrecosto, "{}: {largo} > {} + {sobrecosto}", lote.id, lote.caracteres);
        assert!(largo <= TOPE_LOTE_CARACTERES + sobrecosto, "{}: {largo}", lote.id);
        // La medición no es una aproximación: el lote mide exactamente su material.
        assert_eq!(largo, lote.caracteres + sobrecosto, "{}", lote.id);
    }
    assert!(taller.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn rehacer_y_rearmar_conservan_idea_revisada_mismo_titulo_ficha_revisada_y_componente_actualizado() {
    let taller = taller(
        &[(1, 3)],
        guion_de_reconstruccion_completa().into_iter().map(|texto| (texto, 10)).collect(),
    );
    let (indice, biblioteca, datos) = (&taller.escriba.indice, &taller.escriba.biblioteca, &taller.datos);
    aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap();
    while taller.escriba.procesar_siguiente(Utc::now()).unwrap() {}
    assert!(cargar_plan(datos, "demo").unwrap().unwrap().terminado.is_some());

    // 1) El usuario marca como revisada y cambia el estado de la idea con el MISMO título que
    //    volverá a generar la reconstrucción.
    let id_misma = id_idea("demo", "motor", "Caché del motor");
    let (mut revisada, cuerpo_revisada) = biblioteca.leer_idea("demo", &id_misma).unwrap();
    revisada.revisada = true;
    revisada.estado = EstadoIdea::Abandonada;
    biblioteca.guardar_idea(&revisada, &cuerpo_revisada, "usuario (web)").unwrap();

    // 2) El usuario marca la ficha actual como revisada.
    let ficha_actual = biblioteca.leer_ficha("demo").unwrap().unwrap();
    let mut rev = biblioteca.leer_revision("demo").unwrap();
    rev.ficha_revisada_hash = Some(alejandria::documento::huella(&ficha_actual));
    biblioteca.guardar_revision("demo", &rev, "usuario (web)").unwrap();

    // 3) La página de componente ya incorporó un acta viva posterior.
    let (mut pagina, cuerpo_pagina) = biblioteca.leer_componente("demo", "motor").unwrap().unwrap();
    pagina.incorporados.push("C-acta-viva-1".into());
    biblioteca.guardar_componente(&pagina, &cuerpo_pagina, "escriba").unwrap();

    let rehecho = taller.escriba.rehacer_reconstruccion(&taller.proyecto).unwrap();
    assert!(!rehecho.ficha, "una ficha revisada no se borra en --rehacer");
    assert_eq!(rehecho.componentes, 0, "un componente con actas incorporadas no se borra");
    assert!(biblioteca.leer_ficha("demo").unwrap().is_some());
    assert!(biblioteca.leer_componente("demo", "motor").unwrap().is_some());

    // Al volver a reconstruir, la idea revisada con el mismo id NO se sobrescribe.
    estimar(indice, biblioteca.raiz(), &taller.proyecto, datos, Utc::now()).unwrap();
    taller.proveedor.agregar(
        guion_de_reconstruccion_completa().into_iter().map(|texto| (texto, 10)).collect::<Vec<_>>(),
    );
    aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap();
    while taller.escriba.procesar_siguiente(Utc::now()).unwrap() {}

    let (conservada, _) = biblioteca.leer_idea("demo", &id_misma).unwrap();
    assert!(conservada.revisada, "la nueva reconstrucción no debe pisar una idea revisada");
    assert_eq!(conservada.estado, EstadoIdea::Abandonada, "debe conservar el estado elegido por el usuario");
}

#[test]
fn aprobar_un_proyecto_no_reabre_trabajos_de_otro_proyecto() {
    let taller = taller(&[(1, 3)], Vec::new());
    let (indice, datos) = (&taller.escriba.indice, &taller.datos);
    // Otro proyecto con un trabajo detenido por presupuesto.
    let ajeno = indice.encolar(TipoTrabajo::ReconstruirLectura, "otro", "L0001").unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(ajeno, PRESUPUESTO_AGOTADO, None).unwrap();

    let encolados = aprobar(indice, &taller.proyecto, datos, 1_000_000, Utc::now()).unwrap();
    assert_eq!(encolados, 1, "solo debe contar los trabajos del proyecto aprobado");
    assert_eq!(
        indice.trabajos_con_error(Some("otro")).unwrap().len(),
        1,
        "el trabajo del otro proyecto debe seguir en error"
    );
}

#[test]
fn estado_estructurado_refleja_progreso_omitidos_detenidos_y_fin() {
    let inicial_taller = taller(&[(1, 2), (3, 3)], Vec::new());
    let (indice, datos) = (&inicial_taller.escriba.indice, &inicial_taller.datos);
    assert_eq!(estado_estructurado(indice, datos, "demo").unwrap(), None);

    aprobar(indice, &inicial_taller.proyecto, datos, 500_000, Utc::now()).unwrap();
    let inicial = estado_estructurado(indice, datos, "demo").unwrap().unwrap();
    assert_eq!(
        inicial,
        EstadoReconstruccion {
            slug: "demo".to_owned(),
            terminada: false,
            lotes_leidos: 0,
            lotes_totales: 2,
            objetivos_armados: 0,
            objetivos_totales: 0,
            tokens_usados: 0,
            presupuesto_tokens: 500_000,
            lotes_omitidos: Vec::new(),
            objetivos_omitidos: Vec::new(),
            omitidos: Vec::new(),
            detenidos: 0,
        }
    );

    let t1 = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(t1.id, FALLO_VALIDACION, None).unwrap();
    let t2 = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(t2.id, "proveedor caído", None).unwrap();

    let pausado = estado_estructurado(indice, datos, "demo").unwrap().unwrap();
    assert!(!pausado.terminada);
    assert_eq!(pausado.omitidos, vec![t1.objetivo.clone()]);
    assert_eq!(pausado.detenidos, 1);

    let completo = taller(
        &[(1, 3)],
        guion_de_reconstruccion_completa()
            .into_iter()
            .map(|texto| (texto, 10))
            .collect(),
    );
    aprobar(&completo.escriba.indice, &completo.proyecto, &completo.datos, 1_000_000, Utc::now()).unwrap();
    while completo.escriba.procesar_siguiente(Utc::now()).unwrap() {}

    let finalizado = estado_estructurado(&completo.escriba.indice, &completo.datos, "demo")
        .unwrap()
        .unwrap();
    assert!(finalizado.terminada);
    assert_eq!(finalizado.lotes_leidos, 1);
    assert_eq!(finalizado.lotes_totales, 1);
    assert!(finalizado.objetivos_totales > 0);
    assert_eq!(finalizado.objetivos_armados, finalizado.objetivos_totales);
    assert!(finalizado.omitidos.is_empty());
    assert_eq!(finalizado.detenidos, 0);
}
