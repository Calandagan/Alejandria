use std::fs;
use std::marker::PhantomData;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use alejandria::app::{self, App};
use alejandria::biblioteca::Biblioteca;
use alejandria::config::{
    Config, ConfigExclusiones, ConfigFuentes, ConfigRutas, ConfigServidor, ConfigVigilante,
};
use alejandria::escriba::Escriba;
use alejandria::escriba::proveedor::ProveedorFijo;
use alejandria::indice::{Consulta, DocIndexado, Indice, TipoDoc, TipoTrabajo};
use alejandria::modelo::{
    Acta, Agente, ArchivoTocado, Cambio, Decision, EstadoDecision, EstadoIdea, EstadoIntegracion,
    FuenteArchivo, Idea, Origen, PaginaComponente, Prueba, ResultadoPrueba, Ubicacion,
    Verificacion, id_cambio_de_acta,
};
use alejandria::proyectos::cargar_proyectos;
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::servicio::herramientas::{
    Estado, ParamsActa, buscar, doc_de_cambio, doc_de_componente, doc_de_decision, doc_de_idea,
    donde_quedamos, donde_quedamos_estructurado, historial_archivo, leer, registrar_acta,
};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::json;
use tempfile::TempDir;

const PROYECTO: &str = "atlas";

fn entorno(ubicacion: Option<&str>) -> (TempDir, Estado) {
    let temporal = TempDir::new().unwrap();
    let raiz_biblioteca = temporal.path().join("biblioteca");
    let biblioteca = Biblioteca::abrir(&raiz_biblioteca, Arc::new(Filtro::nuevo())).unwrap();
    let ruta_ubicacion = ubicacion.map(str::to_owned).unwrap_or_else(|| {
        let ruta = temporal.path().join("proyecto");
        fs::create_dir_all(&ruta).unwrap();
        ruta.to_string_lossy().replace('\\', "/")
    });
    let carpeta_proyecto = raiz_biblioteca.join(PROYECTO);
    fs::create_dir_all(&carpeta_proyecto).unwrap();
    fs::write(
        carpeta_proyecto.join("proyecto.toml"),
        format!(
            "nombre = \"Atlas\"\n\
             slug = \"{PROYECTO}\"\n\n\
             [[ubicaciones]]\n\
             ruta = \"{ruta_ubicacion}\"\n\
             tipo = \"git\"\n\
             rama_principal = \"main\"\n"
        ),
    )
    .unwrap();
    let indice = Indice::abrir(&temporal.path().join("indice.db")).unwrap();
    let filtro = Arc::new(Filtro::nuevo());
    let exclusiones = Exclusiones::desde(&[], temporal.path()).unwrap();
    (
        temporal,
        Estado {
            biblioteca,
            indice,
            filtro,
            exclusiones,
        },
    )
}

/// Registra otro proyecto en la biblioteca del entorno, como lo haría el usuario a mano.
fn registrar_proyecto(temporal: &TempDir, slug: &str, nombre: &str) {
    let carpeta = temporal.path().join("biblioteca").join(slug);
    fs::create_dir_all(&carpeta).unwrap();
    fs::write(
        carpeta.join("proyecto.toml"),
        format!("nombre = \"{nombre}\"\nslug = \"{slug}\"\n"),
    )
    .unwrap();
}

fn parametros(carpeta: &str, que_hice: &str) -> ParamsActa {
    ParamsActa {
        proyecto: PROYECTO.into(),
        modelo: "modelo-prueba".into(),
        carpeta: carpeta.into(),
        que_hice: que_hice.into(),
        por_que: "Mantener el contexto del trabajo".into(),
        verificacion: "cargo test pasó".into(),
        pendiente: "Revisar el cambio".into(),
        archivos: Some(vec![format!("{carpeta}/src/lib.rs")]),
        ideas: Some("Idea futura".into()),
        sesion: Some("sesion-prueba".into()),
    }
}

fn carpeta_temporal(temporal: &TempDir) -> String {
    temporal
        .path()
        .join("proyecto")
        .to_string_lossy()
        .replace('\\', "/")
}

fn git(carpeta: &Path, argumentos: &[&str]) {
    let estado = Command::new("git")
        .arg("-C")
        .arg(carpeta)
        .args(["-c", "user.name=Prueba", "-c", "user.email=prueba@local"])
        .args(argumentos)
        .status()
        .unwrap();
    assert!(estado.success(), "falló git {argumentos:?}");
}

/// Un acta de diciembre de 2026 con la fecha fijada por el día, para que el orden sea
/// determinista. Se guarda directo en la biblioteca, sin pasar por `registrar_acta`.
fn guardar_acta_del_dia(
    estado: &Estado,
    dia: u32,
    que_hice: &str,
    pendiente: &str,
    ideas: &str,
) -> Acta {
    estado
        .biblioteca
        .guardar_acta(acta_del_dia(dia, que_hice, pendiente, ideas))
        .unwrap()
}

fn acta_del_dia(dia: u32, que_hice: &str, pendiente: &str, ideas: &str) -> Acta {
    Acta {
        id: String::new(),
        proyecto: PROYECTO.into(),
        fecha: Utc.with_ymd_and_hms(2026, 12, dia, 12, 0, 0).unwrap(),
        agente: Agente {
            herramienta: "codex".into(),
            modelo: Some("modelo-prueba".into()),
        },
        cliente_mcp: "codex-cli".into(),
        carpeta: "D:/proyecto".into(),
        que_hice: que_hice.into(),
        por_que: "Mantener el contexto del trabajo".into(),
        verificacion_declarada: "cargo test pasó".into(),
        pendiente: pendiente.into(),
        archivos_declarados: vec![],
        ideas: ideas.into(),
        sesion: None,
        ubicacion: Ubicacion {
            carpeta: "D:/proyecto".into(),
            rama: Some("main".into()),
            commit: None,
            integracion: EstadoIntegracion::SoloEnCopiaDeTrabajo,
        },
        archivos_git: vec![],
        archivos_sin_commit: 0,
        secretos_eliminados: 0,
    }
}

/// El cambio que el escriba derivaría de `acta`.
fn cambio_de(acta: &Acta, titulo: &str, fuentes: &[&str]) -> Cambio {
    Cambio {
        id: id_cambio_de_acta(&acta.id),
        acta_id: Some(acta.id.clone()),
        proyecto: acta.proyecto.clone(),
        fecha: acta.fecha,
        agente: acta.agente.clone(),
        titulo: titulo.into(),
        componentes: vec![],
        ubicacion: acta.ubicacion.clone(),
        archivos: vec![],
        commits: vec![],
        verificacion: Verificacion {
            estado: "pasó".into(),
            pruebas: vec![],
        },
        pendiente: String::new(),
        origen: Origen::Acta,
        fuentes: fuentes.iter().map(|fuente| (*fuente).to_owned()).collect(),
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    }
}

fn indexar(
    estado: &Estado,
    id: &str,
    tipo: TipoDoc,
    titulo: &str,
    cuerpo: &str,
    ruta: &str,
    agente: Option<&str>,
) {
    estado
        .indice
        .indexar(&DocIndexado {
            id: id.into(),
            proyecto: PROYECTO.into(),
            tipo,
            titulo: titulo.into(),
            cuerpo: cuerpo.into(),
            ruta: ruta.into(),
            fecha: "2026-12-05T12:00:00Z".into(),
            agente: agente.map(str::to_owned),
        })
        .unwrap();
}

fn consulta(texto: &str) -> Consulta {
    Consulta {
        texto: texto.into(),
        proyecto: None,
        tipo: None,
        agente: None,
        desde: None,
        hasta: None,
        limite: 10,
    }
}

/// El texto de una sección `## <titulo>` de `donde_quedamos`, sin la siguiente.
fn seccion<'a>(salida: &'a str, titulo: &str) -> &'a str {
    let inicio = salida
        .find(&format!("## {titulo}\n"))
        .unwrap_or_else(|| panic!("falta la sección {titulo} en:\n{salida}"));
    let resto = &salida[inicio..];
    let fin = resto[3..].find("\n## ").map_or(resto.len(), |posicion| posicion + 3);
    &resto[..fin]
}

#[test]
fn acta_visible_al_instante() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    let texto = "Se corrigió el cálculo de la racha";

    registrar_acta(&estado, "codex-cli", parametros(&carpeta, texto)).unwrap();
    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.contains("[pendiente de procesar]"));
    assert!(salida.contains(texto));
}

#[test]
fn acta_pendiente_identifica_la_verificacion_declarada() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    let mut datos = parametros(&carpeta, "Se registró una verificación larga");
    datos.verificacion = format!("cargo test declarado {}", "detalle ".repeat(80));
    registrar_acta(&estado, "codex-cli", datos).unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.contains("pruebas (declaradas): cargo test declarado"), "{salida}");
}

#[test]
fn la_verificacion_declarada_se_etiqueta_antes_de_recortar_que() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio con prueba", "", "");
    let mut cambio = cambio_de(&acta, "Cambio con prueba", &[]);
    cambio.verificacion.pruebas = vec![Prueba {
        que: "x".repeat(900),
        donde: "local".into(),
        resultado: ResultadoPrueba::NoConcluyente,
        evidencia: format!("acta:{} (declarado, sin evidencia)", acta.id),
    }];
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    let linea = salida.lines().find(|linea| linea.contains(&cambio.id)).unwrap();
    assert!(linea.contains("pruebas: 1 sin conclusión"), "{linea}");
    let detalle = salida
        .lines()
        .find(|linea| linea.contains("declarado por el agente, sin evidencia:"))
        .unwrap();
    assert!(detalle.contains(&format!("(acta:{})", acta.id)), "{detalle}");
    assert!(!detalle.contains(&"x".repeat(900)), "{detalle}");
    assert!(detalle.chars().count() < 220, "{detalle}");
}

#[test]
fn cambio_muestra_titulo_por_que_y_agente_con_modelo() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Se actualizó el sincronizador", "", "");
    let cambio = cambio_de(&acta, "Actualización del sincronizador", &[]);
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    let linea = salida.lines().find(|linea| linea.contains(&cambio.id)).unwrap();
    assert!(linea.contains("codex (modelo-prueba)"), "{linea}");
    assert!(linea.contains(" · Actualización del sincronizador · codex"), "{linea}");
    assert!(!linea.contains("Se actualizó el sincronizador"), "{linea}");
    assert!(linea.contains("por qué: Mantener el contexto del trabajo"), "{linea}");
}

#[test]
fn ficha_larga_usa_el_espacio_disponible_y_muestra_como_leerla() {
    let (_temporal, estado) = entorno(None);
    let ficha = format!(
        "# Qué es\n\n{}\n\n# Componentes\n\n{}\n\n# Estado y reglas clave\n\nEstado crítico conservado al inicio.",
        "Descripción completa. ".repeat(180),
        "Componente importante. ".repeat(180),
    );
    estado.biblioteca.guardar_ficha(PROYECTO, &ficha, "Biblioteca").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    let resumen_ficha = seccion(&salida, "Ficha");
    assert!(salida.chars().count() <= 6000);
    assert!(resumen_ficha.chars().count() > 1200, "{}", resumen_ficha.chars().count());
    assert!(resumen_ficha.contains("[recortado: leer(\"FICHA:atlas\")]") , "{resumen_ficha}");
    assert!(resumen_ficha.contains("# Estado y reglas clave\n\nEstado crítico conservado al inicio."));
    let completo = leer(&estado, "FICHA:atlas", "completo").unwrap();
    assert!(completo.contains(&ficha));
}

#[test]
fn sin_duplicados_tras_escriba() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    registrar_acta(
        &estado,
        "codex-cli",
        parametros(&carpeta, "Se actualizó el simulador"),
    )
    .unwrap();
    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);
    let cambio_id = id_cambio_de_acta(&acta.id);
    let cambio = Cambio {
        id: cambio_id.clone(),
        acta_id: Some(acta.id.clone()),
        proyecto: acta.proyecto,
        fecha: acta.fecha,
        agente: acta.agente,
        titulo: "Se actualizó el simulador".into(),
        componentes: vec!["simulador".into()],
        ubicacion: acta.ubicacion,
        archivos: vec![ArchivoTocado {
            ruta: "src/lib.rs".into(),
            fuente: FuenteArchivo::Declarado,
        }],
        commits: vec![],
        verificacion: Verificacion {
            estado: "pasó".into(),
            pruebas: vec![],
        },
        pendiente: String::new(),
        origen: Origen::Acta,
        fuentes: vec![format!("acta:{}", acta.id)],
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    };
    estado
        .biblioteca
        .guardar_cambio(&cambio, "Cambio validado", "escriba")
        .unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    assert!(salida.contains(&cambio_id));
    assert!(!salida.contains(&acta.id));
}

#[test]
fn tope_de_tamano() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    let texto = format!("{}{}", "Detalle extenso ", "x".repeat(10_000));
    for _ in 0..50 {
        registrar_acta(&estado, "codex-cli", parametros(&carpeta, &texto)).unwrap();
    }

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    assert!(salida.chars().count() <= 6000);
}

#[test]
fn carpeta_fuera_del_proyecto() {
    let (_temporal, estado) = entorno(Some("F:/Atlas"));

    let error = registrar_acta(
        &estado,
        "codex-cli",
        parametros("C:/otra", "Intento fuera de la ubicación"),
    )
    .unwrap_err();

    assert!(error.to_string().contains("F:/Atlas"));
}

#[test]
fn acta_gigante_y_con_secreto() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    let secreto = "ghp_abcdefghijklmnopqrstuvwxyz1234567890";
    let texto = format!("{} {} {}", "A".repeat(100), secreto, "B".repeat(20_000));
    registrar_acta(&estado, "codex-cli", parametros(&carpeta, &texto)).unwrap();

    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);
    assert!(!acta.que_hice.contains(secreto));
    assert!(acta.que_hice.ends_with("[recortado]"));
}

#[test]
fn leer_mensaje_de_conversacion() {
    let (_temporal, estado) = entorno(None);
    let cuerpo = (1..=5)
        .map(|n| {
            format!(
                "### m{n} · usuario · 2026-12-05T12:00:00Z\n\ntexto del mensaje {n}\n"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    estado
        .indice
        .indexar(&DocIndexado {
            id: "conv:codex:s".into(),
            proyecto: PROYECTO.into(),
            tipo: TipoDoc::Conversacion,
            titulo: "Conversación de prueba".into(),
            cuerpo,
            ruta: "conversaciones/codex/s.md".into(),
            fecha: "2026-12-05T12:00:00Z".into(),
            agente: Some("codex".into()),
        })
        .unwrap();

    let salida = leer(&estado, "conv:codex:s#m3", "completo").unwrap();
    assert!(salida.contains("texto del mensaje 3"));
}

#[test]
fn historial_archivo_acepta_ruta_absoluta_con_otras_mayusculas() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    estado
        .indice
        .registrar_archivos(
            "C-20261205-120000-abcd",
            PROYECTO,
            &[ArchivoTocado {
                ruta: "src/Alpha.rs".into(),
                fuente: FuenteArchivo::Git,
            }],
            "2026-12-05T12:00:00Z",
        )
        .unwrap();
    let ruta = format!("{carpeta}/SRC/alpha.RS");

    let salida = historial_archivo(&estado, PROYECTO, &ruta).unwrap();
    assert!(salida.contains("C-20261205-120000-abcd"));
}

// ---------------------------------------------------------------------------------------------
// Ronda de corrección 1
// ---------------------------------------------------------------------------------------------

/// Ítem 1: lo que registra MCP es lo que el escriba necesita. Con rutas relativas (`""` cuando
/// el agente trabaja en la raíz) el escriba descartaba todos los archivos, no veía el diff y no
/// encontraba la conversación: cada `C-…` salía sin archivos ni evidencia.
#[test]
fn acta_registrada_por_mcp_sirve_al_escriba() {
    let (temporal, estado) = entorno(None);
    let raiz = temporal.path().join("proyecto");
    let archivo = raiz.join("src").join("lib.rs");
    fs::create_dir_all(archivo.parent().unwrap()).unwrap();
    fs::write(&archivo, "linea vieja\n").unwrap();
    git(&raiz, &["init", "-b", "main"]);
    git(&raiz, &["add", "."]);
    git(&raiz, &["commit", "-m", "base"]);
    fs::write(&archivo, "linea vieja\nlinea nueva del cambio\n").unwrap();
    let carpeta = carpeta_temporal(&temporal);

    registrar_acta(
        &estado,
        "codex-cli",
        parametros(&carpeta, "Se agregó la línea nueva"),
    )
    .unwrap();

    // Lo que ve el escriba: un trabajo con el slug y el id del acta.
    let trabajo = estado.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);
    assert_eq!(trabajo.tipo, TipoTrabajo::ProcesarActa);
    assert_eq!(trabajo.proyecto, PROYECTO);
    assert_eq!(trabajo.objetivo, acta.id);
    // El acta guarda rutas absolutas: la raíz de la ubicación y la carpeta de trabajo.
    assert_eq!(acta.ubicacion.carpeta, carpeta);
    assert_eq!(acta.carpeta, carpeta);

    let proveedor = Arc::new(ProveedorFijo::nuevo(vec![Ok(json!({
        "titulo": "Línea nueva en la biblioteca",
        "cuerpo": format!("Se agregó una línea [fuente: acta:{}].", acta.id),
        "componentes": []
    })
    .to_string())]));
    let escriba = Escriba {
        biblioteca: estado.biblioteca.clone(),
        indice: Indice::abrir(&temporal.path().join("indice.db")).unwrap(),
        proyectos: cargar_proyectos(estado.biblioteca.raiz()).unwrap(),
        proveedor: proveedor.clone(),
        tope_tokens_diario: 1000,
        trabajos_simultaneos: 1,
        avance: Mutex::new(()),
        exclusiones: Exclusiones::desde(&[], temporal.path()).unwrap(),
        datos: temporal.path().to_path_buf(),
        idioma: alejandria::config::Idioma::Es,
    };
    escriba
        .procesar_acta(&trabajo.proyecto, &trabajo.objetivo)
        .unwrap();

    let (cambio, _) = estado
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio_de_acta(&acta.id))
        .unwrap();
    assert!(
        cambio.archivos.iter().any(|archivo| archivo.ruta == "src/lib.rs"),
        "archivos del cambio: {:?}",
        cambio.archivos
    );
    // El diff de git también le llegó al modelo.
    let enviado = &proveedor.recibido()[0];
    assert!(
        enviado.contains("+linea nueva del cambio"),
        "el material no trae el diff:\n{enviado}"
    );
}

/// `donde_quedamos` identifica la carpeta absoluta en la que trabajó el agente.
#[test]
fn donde_quedamos_muestra_la_carpeta_absoluta() {
    let (temporal, estado) = entorno(None);
    let raiz = carpeta_temporal(&temporal);
    fs::create_dir_all(temporal.path().join("proyecto").join("src")).unwrap();

    registrar_acta(&estado, "codex-cli", parametros(&raiz, "Trabajo en la raíz")).unwrap();
    registrar_acta(
        &estado,
        "codex-cli",
        parametros(&format!("{raiz}/src"), "Trabajo en el código"),
    )
    .unwrap();
    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    let linea_raiz = salida.lines().find(|l| l.contains("Trabajo en la raíz")).unwrap();
    let linea_src = salida.lines().find(|l| l.contains("Trabajo en el código")).unwrap();
    // La carpeta absoluta se muestra tal cual; sin rama o integración conocidas no hay relleno.
    assert!(linea_raiz.contains(&format!("carpeta {raiz}")), "{linea_raiz}");
    assert!(linea_src.contains(&format!("carpeta {raiz}/src")), "{linea_src}");
    assert!(!linea_raiz.contains("sin rama"), "{linea_raiz}");
    assert!(!linea_raiz.contains("integración desconocido"), "{linea_raiz}");
    assert!(salida.contains(&raiz), "{salida}");
}

#[test]
fn acta_en_repo_anidado_usa_la_raiz_git_y_acepta_archivo_absoluto() {
    let temporal = TempDir::new().unwrap();
    let ubicacion = temporal.path().join("proyecto");
    let worktree = ubicacion.join(".claude/worktrees/feature");
    let archivo = worktree.join("src/lib.rs");
    fs::create_dir_all(archivo.parent().unwrap()).unwrap();
    git(&worktree, &["init", "-b", "feature"]);
    fs::write(&archivo, "contenido base\n").unwrap();
    git(&worktree, &["add", "src/lib.rs"]);
    git(&worktree, &["commit", "-m", "base"]);
    fs::write(&archivo, "contenido nuevo\n").unwrap();
    let ubicacion_texto = ubicacion.to_string_lossy().replace('\\', "/");
    let (biblioteca_temporal, estado) = entorno(Some(&ubicacion_texto));
    let mut parametros = parametros(&worktree.to_string_lossy(), "Trabajo en un worktree");
    parametros.archivos = Some(vec![archivo.to_string_lossy().replace('\\', "/")]);

    registrar_acta(&estado, "codex-cli", parametros).unwrap();
    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);

    assert_eq!(acta.ubicacion.carpeta, worktree.to_string_lossy().replace('\\', "/"));
    assert_eq!(acta.archivos_declarados, ["src/lib.rs"]);
    assert_eq!(acta.archivos_git, ["src/lib.rs"]);
    assert_eq!(acta.archivos_sin_commit, 1);
    drop(biblioteca_temporal);
}

#[test]
fn archivos_git_solo_guarda_los_declarados_que_estan_sucios() {
    let (temporal, estado) = entorno(None);
    let raiz = temporal.path().join("proyecto");
    fs::create_dir_all(&raiz).unwrap();
    for nombre in ["limpio.rs", "modificado.rs", "sin-declarar.rs"] {
        fs::write(raiz.join(nombre), "base\n").unwrap();
    }
    git(&raiz, &["init", "-b", "main"]);
    git(&raiz, &["add", "."]);
    git(&raiz, &["commit", "-m", "base"]);
    fs::write(raiz.join("modificado.rs"), "cambio\n").unwrap();
    fs::write(raiz.join("sin-declarar.rs"), "cambio\n").unwrap();
    fs::create_dir_all(raiz.join("nuevo")).unwrap();
    fs::write(raiz.join("nuevo/archivo.rs"), "nuevo\n").unwrap();
    let mut parametros = parametros(&raiz.to_string_lossy(), "Trabajo con cambios");
    parametros.archivos = Some(vec![
        "limpio.rs".into(),
        "modificado.rs".into(),
        "nuevo/archivo.rs".into(),
    ]);

    registrar_acta(&estado, "codex-cli", parametros).unwrap();
    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);

    assert_eq!(acta.archivos_git, ["modificado.rs", "nuevo/archivo.rs"]);
    assert_eq!(acta.archivos_sin_commit, 3);
}

/// Ítem 2: con actas largas la cola de `donde_quedamos` (Pendiente y Avisos) tiene que seguir
/// ahí: son justo la señal de "dónde quedamos".
#[test]
fn donde_quedamos_conserva_pendiente_avisos_e_ideas_con_actas_largas() {
    let (_temporal, estado) = entorno(None);
    for dia in 1..=8 {
        guardar_acta_del_dia(
            &estado,
            dia,
            &format!("Trabajo {dia} {}", "x".repeat(3000)),
            &format!("Pendiente-{dia}: revisar el módulo {dia}"),
            &format!("Idea-{dia}: probar otra forma {dia}"),
        );
    }
    let trabajo_id = estado
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, "A-20261201-120000-aaaa")
        .unwrap();
    estado.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    estado
        .indice
        .fallar_trabajo(trabajo_id, "fallo-del-proveedor-de-prueba", None)
        .unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.chars().count() <= 6000, "mide {}", salida.chars().count());
    assert!(salida.contains("## Pendiente"));
    assert!(salida.contains("## Avisos"));
    assert!(salida.contains("## Ideas"));
    assert!(salida.contains("Pendiente-8: revisar el módulo 8"));
    assert!(salida.contains("fallo-del-proveedor-de-prueba"));
    assert!(salida.contains("Idea-8: probar otra forma 8"));
}

/// Ítem 2: topes por elemento. Cada línea de "Últimos cambios" mide 450 o menos; cada
/// pendiente, aviso e idea, 200 o menos.
#[test]
fn donde_quedamos_recorta_cada_elemento() {
    let (_temporal, estado) = entorno(None);
    let largo = "y".repeat(1000);
    guardar_acta_del_dia(
        &estado,
        3,
        &format!("Trabajo largo {largo}"),
        &format!("Pendiente largo {largo}"),
        &format!("Idea larga {largo}"),
    );
    let trabajo_id = estado
        .indice
        .encolar(TipoTrabajo::Ficha, PROYECTO, PROYECTO)
        .unwrap();
    estado.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    estado
        .indice
        .fallar_trabajo(trabajo_id, &format!("Aviso largo {largo}"), None)
        .unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    for (titulo, tope) in [
        ("Últimos cambios", 450),
        ("Pendiente", 200),
        ("Ideas", 200),
        ("Avisos", 200),
    ] {
        let lineas: Vec<_> = seccion(&salida, titulo)
            .lines()
            .filter(|linea| linea.starts_with("- "))
            .collect();
        assert_eq!(lineas.len(), 1, "sección {titulo}:\n{salida}");
        let medida = lineas[0].chars().count();
        assert!(medida <= tope, "la línea de {titulo} mide {medida}: {}", lineas[0]);
        assert!(lineas[0].contains("[recortado]"), "{}", lineas[0]);
    }
}

/// Ítem 3: un `C-…` sin acta (un trabajo "sin acta") también aparece.
#[test]
fn cambio_sin_acta_aparece_en_donde_quedamos() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 4, "Trabajo de otro agente", "", "");
    let mut cambio = cambio_de(&acta, "Cambio hallado por el barrido", &[]);
    cambio.id = "C-20261204-130000-ffff".into();
    cambio.acta_id = None;
    cambio.origen = Origen::SinActa;
    estado
        .biblioteca
        .guardar_cambio(&cambio, "Cuerpo del cambio", "escriba")
        .unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.contains("C-20261204-130000-ffff"), "{salida}");
    assert!(salida.contains("Cambio hallado por el barrido"));
    // El acta suelta sigue, pendiente de procesar.
    assert!(salida.contains(&acta.id));
}

/// Ítem 3: con 10 actas y 3 cambios, cada cambio sale una sola vez, no sale el acta que
/// reemplaza y hay a lo sumo 6 entradas MCP.
#[test]
fn con_diez_actas_y_tres_cambios_no_hay_duplicados_y_son_seis() {
    let (_temporal, estado) = entorno(None);
    let actas: Vec<Acta> = (1..=10)
        .map(|dia| guardar_acta_del_dia(&estado, dia, &format!("Trabajo del día {dia}"), "", ""))
        .collect();
    let con_cambio = [9usize, 6, 5];
    let cambios: Vec<Cambio> = con_cambio
        .iter()
        .map(|dia| {
            let acta = &actas[dia - 1];
            let cambio = cambio_de(acta, &format!("Cambio del día {dia}"), &[]);
            estado
                .biblioteca
                .guardar_cambio(&cambio, "Cuerpo del cambio", "escriba")
                .unwrap();
            cambio
        })
        .collect();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    let entradas: Vec<_> = seccion(&salida, "Últimos cambios")
        .lines()
        .filter(|linea| linea.starts_with("- "))
        .collect();
    assert_eq!(entradas.len(), 6, "{salida}");
    for cambio in &cambios {
        let veces = entradas.iter().filter(|linea| linea.contains(&cambio.id)).count();
        assert_eq!(veces, 1, "{} debe salir una vez:\n{salida}", cambio.id);
        let acta_id = cambio.acta_id.as_deref().unwrap();
        assert!(!salida.contains(acta_id), "{acta_id} no debe salir:\n{salida}");
    }
    // Los días 10, 8 y 7 salen como actas. Del 1 al 4 quedan fuera.
    for dia in [10usize, 8, 7] {
        assert!(salida.contains(&actas[dia - 1].id), "falta el acta del día {dia}");
    }
    for dia in 1..=4 {
        assert!(!salida.contains(&actas[dia - 1].id), "sobra el acta del día {dia}");
    }
}

/// Ítem 4: un resultado de `buscar` ocupa exactamente una línea, aunque el título y el
/// fragmento traigan saltos de línea.
#[test]
fn buscar_devuelve_una_linea_por_resultado() {
    let (_temporal, estado) = entorno(None);
    indexar(
        &estado,
        "doc:c:/uno.md",
        TipoDoc::DocProyecto,
        "Título\ncon\n\nsaltos",
        "Primera línea\n\nel zorzal canta\n\nlínea final",
        "uno.md",
        None,
    );
    indexar(
        &estado,
        "doc:c:/dos.md",
        TipoDoc::DocProyecto,
        "Otro",
        "\n\n\nun zorzal\n\n\n",
        "dos.md",
        None,
    );

    let salida = buscar(&estado, consulta("zorzal")).unwrap();

    let lineas: Vec<_> = salida.lines().collect();
    assert_eq!(lineas.len(), 2, "{salida:?}");
    for linea in lineas {
        assert!(linea.starts_with("doc:c:/"), "{linea:?}");
        assert!(linea.contains(" — "), "{linea:?}");
        assert!(linea.contains("[zorzal]"), "{linea:?}");
    }
    assert!(salida.contains("Título con saltos"));
}

/// Ítem 5: la ficha todavía no se indexa (lo hará la Task 10), pero `leer("FICHA:<slug>")`
/// debe encontrarla en la biblioteca.
#[test]
fn leer_ficha_aun_sin_indexar() {
    let (_temporal, estado) = entorno(None);
    estado
        .biblioteca
        .guardar_ficha(PROYECTO, "# Atlas\n\nSimulador de carreras.", "escriba")
        .unwrap();

    let salida = leer(&estado, &format!("FICHA:{PROYECTO}"), "completo").unwrap();

    assert!(salida.contains("Simulador de carreras."), "{salida}");
    assert!(salida.contains(&format!("FICHA:{PROYECTO}")));
}

/// Ítem 5: sin ficha no es un error: es el mismo texto que usa `donde_quedamos`.
#[test]
fn leer_ficha_inexistente_no_es_error() {
    let (_temporal, estado) = entorno(None);

    let salida = leer(&estado, &format!("FICHA:{PROYECTO}"), "resumen").unwrap();

    assert_eq!(salida, "(sin ficha todavía)");
}

/// Ítem 7: el tope de `limite` vale para cualquier llamador de `buscar`.
#[test]
fn buscar_acota_el_limite_a_cincuenta() {
    let (_temporal, estado) = entorno(None);
    for n in 0..60 {
        indexar(
            &estado,
            &format!("doc:c:/archivo-{n}.md"),
            TipoDoc::DocProyecto,
            &format!("Archivo {n}"),
            "la palabra coincidente aparece aquí",
            &format!("archivo-{n}.md"),
            None,
        );
    }
    let mut pedido = consulta("coincidente");
    pedido.limite = 1000;

    let salida = buscar(&estado, pedido).unwrap();

    assert_eq!(salida.lines().count(), 50);
}

/// Ítem 8: `leer` acepta la ruta absoluta de un documento, con `\` y otras mayúsculas.
#[test]
fn leer_acepta_la_ruta_absoluta_de_un_documento() {
    let (_temporal, estado) = entorno(None);
    indexar(
        &estado,
        "doc:c:/trabajo/alejandría/docs/arquitectura.md",
        TipoDoc::DocProyecto,
        "Arquitectura",
        "El plan maestro del proyecto",
        "docs/Arquitectura.md",
        None,
    );

    let salida = leer(
        &estado,
        r"C:\Trabajo\Alejandría\Docs\Arquitectura.md",
        "resumen",
    )
    .unwrap();

    assert!(salida.contains("El plan maestro del proyecto"), "{salida}");
}

/// Ítem 8: si no se encuentra, el error dice qué formas acepta.
#[test]
fn leer_no_encontrado_dice_que_formas_acepta() {
    let (_temporal, estado) = entorno(None);

    for valor in ["C:/no/existe.md", "A-20261205-120000-0000", "conv:codex:nada"] {
        let error = leer(&estado, valor, "resumen").unwrap_err().to_string();
        for forma in ["A-", "C-", "FICHA:", "conv:", "doc:", "ruta absoluta"] {
            assert!(error.contains(forma), "falta {forma} en: {error}");
        }
    }
}

/// Ítem 9: el índice se puede reconstruir y la cola no. Si indexar falla, el acta igual queda
/// guardada y en la cola del escriba.
#[test]
fn acta_en_cola_aunque_falle_el_indice() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    // Se rompe el índice de texto desde otra conexión: `indexar` falla, `encolar` no.
    let otra = rusqlite::Connection::open(temporal.path().join("indice.db")).unwrap();
    otra.execute_batch("DROP TABLE documentos_fts;").unwrap();
    drop(otra);

    let error = registrar_acta(&estado, "codex-cli", parametros(&carpeta, "Trabajo sin índice"))
        .unwrap_err()
        .to_string();

    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);
    let trabajo = estado
        .indice
        .tomar_trabajo(Utc::now())
        .unwrap()
        .expect("el acta debe estar en la cola");
    assert_eq!(trabajo.objetivo, acta.id);
    // El error le dice al agente que no repita el registro.
    assert!(error.contains("cola"), "{error}");
}

/// Ítem 11: un filtro vacío es un filtro ausente, y `proyecto` acepta el nombre o el slug.
#[test]
fn buscar_trata_los_filtros_vacios_como_ausentes() {
    let (_temporal, estado) = entorno(None);
    indexar(
        &estado,
        "A-20261205-120000-0001",
        TipoDoc::Acta,
        "Acta de prueba",
        "texto con la palabra faro",
        "actas/2026/12/A-20261205-120000-0001.md",
        Some("codex"),
    );
    let mut pedido = consulta("faro");
    pedido.proyecto = Some(String::new());
    pedido.agente = Some(String::new());
    pedido.desde = Some(String::new());
    pedido.hasta = Some(String::new());

    let con_vacios = buscar(&estado, pedido).unwrap();
    assert!(con_vacios.contains("A-20261205-120000-0001"), "{con_vacios}");

    // El nombre del proyecto (no solo el slug), sin distinguir mayúsculas.
    for nombre in ["Atlas", "ATLAS", PROYECTO] {
        let mut pedido = consulta("faro");
        pedido.proyecto = Some(nombre.into());
        let salida = buscar(&estado, pedido).unwrap();
        assert!(salida.contains("A-20261205-120000-0001"), "{nombre}: {salida}");
    }

    // Un proyecto que no existe sí es un error, como en las otras herramientas.
    let mut pedido = consulta("faro");
    pedido.proyecto = Some("no-existe".into());
    let error = buscar(&estado, pedido).unwrap_err().to_string();
    assert!(error.contains("No encontré el proyecto"), "{error}");
}

/// Ítem 12: `to_lowercase` de los dos lados: `ALEJANDRÍA` encuentra `Alejandría`.
#[test]
fn resolver_proyecto_no_distingue_mayusculas_en_unicode() {
    let (temporal, estado) = entorno(None);
    registrar_proyecto(&temporal, "alejandria", "Alejandría");

    let salida = donde_quedamos(&estado, "ALEJANDRÍA").unwrap();

    assert!(salida.starts_with("# Alejandría (alejandria)"), "{salida}");
}

/// Ítem 13: una carpeta con `..` se rechaza: sin eso, `git::estado` correría fuera del proyecto.
#[test]
fn carpeta_con_puntos_puntos_se_rechaza() {
    let (temporal, estado) = entorno(None);
    let carpeta = format!("{}/../fuera", carpeta_temporal(&temporal));

    let error = registrar_acta(&estado, "codex-cli", parametros(&carpeta, "Intento con .."))
        .unwrap_err()
        .to_string();

    assert!(error.contains(".."), "{error}");
    assert!(estado.biblioteca.listar_actas(PROYECTO).unwrap().is_empty());
}

/// Ítem 15: `ParamsActa` guarda texto sin filtrar; con `Debug` cualquier `{:?}` lo volcaría a un
/// log. La prueba falla a la hora de ejecutar si el tipo vuelve a implementarlo.
#[test]
fn params_acta_no_implementa_debug() {
    trait SinDebug {
        fn tiene_debug(&self) -> bool {
            false
        }
    }
    struct Sonda<T>(PhantomData<T>);
    impl<T: std::fmt::Debug> Sonda<T> {
        // Un método propio gana al del trait cuando `T: Debug`.
        fn tiene_debug(&self) -> bool {
            true
        }
    }
    impl<T> SinDebug for Sonda<T> {}

    assert!(!Sonda::<ParamsActa>(PhantomData).tiene_debug());
    assert!(Sonda::<String>(PhantomData).tiene_debug());
}

/// Ítem 16: `completo` tiene tope de 40 000 caracteres. En una conversación el cierre dice cómo
/// leer mensajes concretos.
#[test]
fn leer_completo_de_una_conversacion_tiene_tope() {
    let (_temporal, estado) = entorno(None);
    let cuerpo = (1..=200)
        .map(|n| {
            format!(
                "### m{n} · usuario · 2026-12-05T12:00:00Z\n\n{}\n",
                "palabra ".repeat(75)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(cuerpo.chars().count() > 100_000);
    indexar(
        &estado,
        "conv:codex:larga",
        TipoDoc::Conversacion,
        "Conversación larga",
        &cuerpo,
        "codex/larga.md",
        Some("codex"),
    );

    let salida = leer(&estado, "conv:codex:larga", "completo").unwrap();

    assert!(salida.chars().count() <= 40_000, "mide {}", salida.chars().count());
    assert!(
        salida.ends_with(r#"[recortado: usa leer("<id>#m<n>") para leer mensajes concretos]"#),
        "cierre: {:?}",
        salida.chars().rev().take(100).collect::<Vec<_>>().into_iter().rev().collect::<String>()
    );
}

/// Ítem 16: en lo que no es conversación el cierre es solo `[recortado]`.
#[test]
fn leer_completo_de_un_documento_tiene_tope() {
    let (_temporal, estado) = entorno(None);
    indexar(
        &estado,
        "doc:c:/grande.md",
        TipoDoc::DocProyecto,
        "Documento grande",
        &"línea de relleno\n".repeat(5000),
        "grande.md",
        None,
    );

    let salida = leer(&estado, "doc:c:/grande.md", "completo").unwrap();

    assert!(salida.chars().count() <= 40_000, "mide {}", salida.chars().count());
    assert!(salida.ends_with("[recortado]"));
    assert!(!salida.contains("mensajes concretos"));
}

/// Ítem 16: el nivel `fuentes` de un `C-…` es la lista `fuentes` del cambio, una por línea.
#[test]
fn leer_fuentes_de_un_cambio_lista_una_por_linea() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Trabajo con fuentes", "", "");
    let fuentes = [
        format!("acta:{}", acta.id),
        "conv:codex:s#m3".to_owned(),
        "commit:abc1234".to_owned(),
    ];
    let cambio = cambio_de(
        &acta,
        "Cambio con fuentes",
        &fuentes.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    estado
        .biblioteca
        .guardar_cambio(&cambio, "Primer párrafo.\n\nSegundo párrafo.", "escriba")
        .unwrap();
    indexar(
        &estado,
        &cambio.id,
        TipoDoc::Cambio,
        "Cambio con fuentes",
        "Primer párrafo [fuente: acta:x].\n\nSegundo párrafo.",
        "atlas/cambios/2026/12/cambio.md",
        Some("codex"),
    );

    let salida = leer(&estado, &cambio.id, "fuentes").unwrap();

    // La primera línea es el encabezado; el resto son las fuentes.
    let lineas: Vec<_> = salida.lines().skip(1).collect();
    assert_eq!(lineas, fuentes.iter().map(String::as_str).collect::<Vec<_>>());
}

/// Ítem 17: el historial dice quién (agente) y por qué (título del cambio, recortado a 120), y
/// acepta una ruta que empieza con `./`.
#[test]
fn historial_archivo_dice_quien_y_por_que() {
    let (_temporal, estado) = entorno(None);
    let titulo = format!("Se rehízo el cálculo {}", "z".repeat(300));
    indexar(
        &estado,
        "C-20261205-120000-abcd",
        TipoDoc::Cambio,
        &titulo,
        "Cuerpo del cambio",
        "atlas/cambios/2026/12/C-20261205-120000-abcd.md",
        Some("codex"),
    );
    estado
        .indice
        .registrar_archivos(
            "C-20261205-120000-abcd",
            PROYECTO,
            &[ArchivoTocado {
                ruta: "src/lib.rs".into(),
                fuente: FuenteArchivo::Git,
            }],
            "2026-12-05T12:00:00Z",
        )
        .unwrap();

    let salida = historial_archivo(&estado, PROYECTO, "./src/lib.rs").unwrap();

    let partes: Vec<_> = salida.split(" · ").collect();
    assert_eq!(partes.len(), 5, "{salida}");
    assert_eq!(partes[0], "C-20261205-120000-abcd");
    assert_eq!(partes[2], "git");
    assert_eq!(partes[3], "codex");
    assert!(partes[4].starts_with("Se rehízo el cálculo"), "{}", partes[4]);
    assert_eq!(partes[4].chars().count(), 120);
    assert!(partes[4].ends_with("[recortado]"));
}

/// Ítem 2: si con los topes por elemento el total aún pasa de 6000, se recortan primero los
/// cambios más antiguos. Pendiente y Avisos se conservan, y los avisos son a lo sumo 5.
#[test]
fn donde_quedamos_recorta_primero_los_cambios_antiguos() {
    let (_temporal, estado) = entorno(None);
    estado
        .biblioteca
        .guardar_ficha(PROYECTO, &format!("# Atlas\n\n{}", "ficha ".repeat(400)), "escriba")
        .unwrap();
    let largo = "w".repeat(400);
    let actas: Vec<Acta> = (1..=8)
        .map(|dia| {
            guardar_acta_del_dia(
                &estado,
                dia,
                &format!("Trabajo {dia} {largo}"),
                &format!("Pendiente {dia} {largo}"),
                &format!("Idea {dia} {largo}"),
            )
        })
        .collect();
    for n in 1..=7 {
        let trabajo_id = estado
            .indice
            .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &format!("A-2026120{n}-120000-aaaa"))
            .unwrap();
        estado.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
        estado
            .indice
            .fallar_trabajo(trabajo_id, &format!("Error {n} {largo}"), None)
            .unwrap();
    }

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.chars().count() <= 6000, "mide {}", salida.chars().count());
    let lineas = |titulo: &str| {
        seccion(&salida, titulo)
            .lines()
            .filter(|linea| linea.starts_with("- "))
            .count()
    };
    // Lo que no se toca: los 8 pendientes y los 5 avisos más recientes.
    assert_eq!(lineas("Pendiente"), 8, "{salida}");
    assert_eq!(lineas("Avisos"), 5, "{salida}");
    assert!(seccion(&salida, "Avisos").contains("(+2 avisos más antiguos omitidos)"));
    assert!(seccion(&salida, "Avisos").contains("Error 7"));
    assert!(!seccion(&salida, "Avisos").contains("Error 2"));
    // Lo que se recorta: los cambios más antiguos; el más reciente se queda.
    let cambios = seccion(&salida, "Últimos cambios");
    assert!(cambios.contains(&actas[7].id), "{cambios}");
    assert!(!cambios.contains(&actas[0].id), "{cambios}");
    assert!(cambios.contains("cambios más antiguos omitidos por el tamaño"), "{cambios}");
}

/// Ítem 18: con ubicaciones anidadas gana la más profunda, como en `proyectos::ubicacion_de`.
#[test]
fn la_ubicacion_mas_profunda_gana() {
    let (temporal, estado) = entorno(None);
    let raiz = carpeta_temporal(&temporal);
    let anidada = format!("{raiz}/sub");
    fs::create_dir_all(temporal.path().join("proyecto").join("sub").join("src")).unwrap();
    fs::write(
        temporal.path().join("biblioteca").join(PROYECTO).join("proyecto.toml"),
        format!(
            "nombre = \"Atlas\"\nslug = \"{PROYECTO}\"\n\n\
             [[ubicaciones]]\nruta = \"{raiz}\"\ntipo = \"carpeta\"\n\n\
             [[ubicaciones]]\nruta = \"{anidada}\"\ntipo = \"carpeta\"\n"
        ),
    )
    .unwrap();

    let mut params = parametros(&format!("{anidada}/src"), "Trabajo en la ubicación anidada");
    params.archivos = Some(vec!["src/src/lib.rs".into()]);
    registrar_acta(&estado, "codex-cli", params).unwrap();

    let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().remove(0);
    assert_eq!(acta.ubicacion.carpeta, anidada);
    assert_eq!(acta.carpeta, format!("{anidada}/src"));
    // Las rutas declaradas quedan relativas a la ubicación elegida (`parametros` declara
    // `<carpeta>/src/lib.rs`).
    assert_eq!(acta.archivos_declarados, ["src/src/lib.rs"]);
}

#[test]
fn r2_la_linea_mcp_conserva_verificacion_aviso_y_motivo() {
    let (temporal, estado) = entorno(None);
    let carpeta = carpeta_temporal(&temporal);
    for (no_identificada, aviso) in [
        (true, "[conversación no identificada]"),
        (false, "[la conversación pudo quedar incompleta]"),
    ] {
        let mut params = parametros(&carpeta, &format!("{}x", "acción ".repeat(57)));
        params.por_que = format!("{}motivo", "motivo ".repeat(42));
        registrar_acta(&estado, "codex-cli", params).unwrap();
        let acta = estado.biblioteca.listar_actas(PROYECTO).unwrap().into_iter()
            .find(|acta| estado.biblioteca.leer_cambio(PROYECTO, &id_cambio_de_acta(&acta.id)).is_err())
            .unwrap();
        let mut cambio = cambio_de(&acta, "Cambio documentado", &[]);
        cambio.conversacion_no_identificada = no_identificada;
        cambio.conversacion_pudo_quedar_incompleta = !no_identificada;
        cambio.verificacion.pruebas = vec![Prueba {
            que: format!("cargo test {}", "x".repeat(90)),
            donde: "local".into(),
            resultado: ResultadoPrueba::Paso,
            evidencia: "conv:codex:s1#m9".into(),
        }];
        estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();
        let salida = donde_quedamos(&estado, PROYECTO).unwrap();
        let linea = salida.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
        assert!(linea.contains("pruebas: 1 pasó"), "{linea}");
        assert!(!linea.contains("cargo test xxx"), "{linea}");
        assert!(linea.contains(aviso), "{linea}");
        assert!(linea.contains("por qué: motivo"), "{linea}");
        assert!(linea.chars().count() <= 450, "{linea}");
        let detalle = salida
            .lines()
            .find(|linea| linea.contains("pasó: cargo test"))
            .unwrap();
        assert!(detalle.contains("(conv:codex:s1#m9)"), "{detalle}");
    }
}

const VERIFICACION_R8: &str = "node --test: 24/24. La revisión comprobó los enlaces del menú, los títulos de las páginas y los mensajes de ayuda de cada formulario en el navegador.";

fn guardar_cambio_r8(estado: &Estado, acta: Acta, titulo: &str, sin_conversacion: bool) -> Cambio {
    let acta = estado.biblioteca.guardar_acta(acta).unwrap();
    let mut cambio = cambio_de(&acta, titulo, &[]);
    cambio.conversacion_no_identificada = sin_conversacion;
    cambio.verificacion.pruebas = vec![Prueba {
        que: VERIFICACION_R8.into(),
        donde: "local".into(),
        resultado: ResultadoPrueba::NoConcluyente,
        evidencia: format!("acta:{} (declarado, sin evidencia)", acta.id),
    }];
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();
    cambio
}

#[test]
fn r8_la_linea_del_cambio_conserva_el_titulo_y_el_motivo() {
    let (_temporal, estado) = entorno(None);
    let mut acta = acta_del_dia(6, "Detalle del cambio en el menú", "", "");
    acta.id = "A-20261206-120000-0001".into();
    acta.agente.herramienta = "rmcp".into();
    acta.agente.modelo = Some("Modelo de ejemplo (modelo-ejemplo), con revisión de enlaces".into());
    acta.carpeta = "F:/Atlas/apps/panel-pc/web".into();
    acta.por_que = "La usuaria pidió traducir el menú y las ayudas para facilitar la navegación. "
        .repeat(5).chars().take(300).collect();
    let inicio_motivo: String = acta.por_que.chars().take(60).collect();
    let titulo = "Textos de navegación y mensajes de ayuda en español para el Panel web";
    let cambio = guardar_cambio_r8(&estado, acta, titulo, false);
    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.contains(&cambio.id)).unwrap();

    let partes: Vec<_> = linea.split(" · ").collect();
    assert_eq!(partes.len(), 7, "{linea}");
    assert_eq!(partes[0], "- C-20261206-120000-0001");
    assert_eq!(partes[1], "2026-12-06");
    assert_eq!(partes[2], titulo, "{linea}");
    assert!(partes[3].starts_with("rmcp (Modelo de ejemplo"), "{linea}");
    assert!(partes[3].chars().count() <= 50 && partes[3].ends_with("[recortado]"), "{linea}");
    assert!(partes[4].starts_with("carpeta F:/Atlas/apps/panel-pc/web"), "{linea}");
    assert!(partes[4].chars().count() <= 90, "{linea}");
    assert_eq!(partes[5], "pruebas: 1 sin conclusión", "{linea}");
    assert!(salida.lines().any(|linea| {
        linea.contains("declarado por el agente, sin evidencia: node --test: 24/24.")
    }), "{salida}");
    assert!(linea.contains(&format!(" · por qué: {inicio_motivo}")), "{linea}");
    assert!(linea.chars().count() <= 450, "{linea}");
}

#[test]
fn r8_el_peor_caso_conserva_el_titulo_la_verificacion_y_el_aviso() {
    let (_temporal, estado) = entorno(None);
    let mut acta = acta_del_dia(6, "Detalle libre", "", "");
    acta.agente.herramienta = "r".repeat(200);
    acta.agente.modelo = None;
    acta.carpeta = format!("F:/{}", "ú".repeat(248));
    acta.por_que = "ó".repeat(400);
    let titulo = "á".repeat(120);
    let cambio = guardar_cambio_r8(&estado, acta, &titulo, true);
    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.contains(&cambio.id)).unwrap();

    assert!(linea.contains(&format!(" · {titulo} · ")), "{linea}");
    assert!(linea.contains(&format!(
        " · pruebas: 1 sin conclusión [conversación no identificada] · por qué: {}",
        "ó".repeat(60)
    )), "{linea}");
    assert!(!linea.contains(VERIFICACION_R8), "{linea}");
    assert!(salida.lines().any(|linea| {
        linea.contains("declarado por el agente, sin evidencia: node --test: 24/24.")
    }), "{salida}");
    assert!(linea.chars().count() <= 450, "{linea}");
}

#[test]
fn r8_nueve_cambios_largos_muestran_seis_en_mcp_dentro_del_tope_total() {
    let (_temporal, estado) = entorno(None);
    let ficha = format!("# Atlas\n\n{}", "Avance del proyecto.\n\n".repeat(350));
    estado.biblioteca.guardar_ficha(PROYECTO, &ficha, "escriba").unwrap();
    let mut cambios = Vec::new();
    for dia in 1..=9 {
        let mut acta = acta_del_dia(dia, "Detalle libre", "", "");
        acta.agente.modelo = Some("modelo largo ".repeat(20));
        acta.carpeta = format!("D:/{}", "carpeta/".repeat(35));
        acta.por_que = "motivo del cambio ".repeat(25);
        let titulo = format!("Cambio del día {dia} {}", "á".repeat(103));
        cambios.push(guardar_cambio_r8(&estado, acta, &titulo, true));
    }

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let seccion_cambios = seccion(&salida, "Últimos cambios");
    let entradas: Vec<_> = seccion_cambios.lines().filter(|linea| linea.starts_with("- ")).collect();
    assert!(salida.chars().count() <= 6000, "mide {}", salida.chars().count());
    assert!(seccion(&salida, "Ficha").contains("[recortado: leer(\"FICHA:atlas\")]"));
    assert_eq!(entradas.len(), 6, "{seccion_cambios}");
    assert_eq!(
        seccion_cambios.lines().nth(1),
        Some(r#"(detalle completo de cada uno: leer("<id>"))"#),
    );
    assert!(seccion_cambios.contains("(+3 cambios más antiguos omitidos por el tamaño)"));
    for (linea, cambio) in entradas.iter().zip(cambios.iter().rev()) {
        assert!(linea.starts_with(&format!("- {} · ", cambio.id)), "{linea}");
    }
    let web = donde_quedamos_estructurado(&estado, PROYECTO).unwrap().unwrap();
    assert_eq!(web.ultimos_cambios().len(), 8);
}

#[test]
fn verificacion_mcp_resume_con_conteos_y_detalla_con_nombre_corto() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio con pruebas variadas", "", "");
    let mut cambio = cambio_de(&acta, "Cambio con pruebas variadas", &[]);
    cambio.verificacion.pruebas = vec![
        Prueba {
            que: r#"Set-Location "D:\Ejemplo\proyecto"; D:\Ejemplo\python.exe -m pytest -q tests\test_alpha.py tests/test_beta.py"#.into(),
            donde: "local".into(),
            resultado: ResultadoPrueba::Paso,
            evidencia: "conv:codex:s1#m3".into(),
        },
        Prueba {
            que: "pytest tests/test_gamma.py".into(),
            donde: "local".into(),
            resultado: ResultadoPrueba::Paso,
            evidencia: "conv:codex:s1#m4".into(),
        },
        Prueba {
            que: r"node --test tests\panel.test.mjs".into(),
            donde: "local".into(),
            resultado: ResultadoPrueba::Fallo,
            evidencia: "conv:codex:s1#m5".into(),
        },
        Prueba {
            que: "python -m eval generico.py".into(),
            donde: "local".into(),
            resultado: ResultadoPrueba::NoConcluyente,
            evidencia: "conv:codex:s1#m6".into(),
        },
        Prueba {
            que: "Se ejecutó la batería genérica y pasó según el agente".into(),
            donde: "local".into(),
            resultado: ResultadoPrueba::NoConcluyente,
            evidencia: format!("acta:{} (declarado, sin evidencia)", acta.id),
        },
    ];
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
    assert!(linea.contains("pruebas: 2 pasaron, 1 falló, 2 sin conclusión"), "{linea}");
    assert!(!linea.contains("test_alpha"), "{linea}");
    for detalle_esperado in [
        "pasó: test_alpha.py, test_beta.py (conv:codex:s1#m3)",
        "pasó: test_gamma.py (conv:codex:s1#m4)",
        "falló: panel.test.mjs (conv:codex:s1#m5)",
        "no concluyente: python -m eval generico.py (conv:codex:s1#m6)",
        &format!(
            "declarado por el agente, sin evidencia: Se ejecutó la batería genérica y pasó según el agente (acta:{})",
            acta.id
        ),
    ] {
        assert!(salida.lines().any(|linea| linea.contains(detalle_esperado)), "{detalle_esperado}:\n{salida}");
    }
    assert!(!salida.contains("Set-Location"), "{salida}");
    assert!(!salida.contains(r"tests\test_alpha"), "{salida}");
    assert!(!salida.contains(r"D:\Ejemplo\python.exe"), "{salida}");
}

#[test]
fn verificacion_mcp_sin_pruebas_muestra_el_estado_en_palabras() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio sin pruebas", "", "");
    let mut cambio = cambio_de(&acta, "Cambio sin pruebas", &[]);
    cambio.verificacion.estado = "sin_probar".into();
    cambio.verificacion.pruebas = vec![];
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
    assert!(linea.contains("pruebas: sin probar"), "{linea}");
    assert!(!salida.contains("sin_probar"), "{salida}");
}

#[test]
fn verificacion_mcp_muestra_como_mucho_diez_detalles_y_luego_la_url() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio con muchas pruebas", "", "");
    let mut cambio = cambio_de(&acta, "Cambio con muchas pruebas", &[]);
    cambio.verificacion.pruebas = (1..=12)
        .map(|numero| Prueba {
            que: format!("pytest tests/test_numero_{numero:02}.py"),
            donde: "local".into(),
            resultado: ResultadoPrueba::Paso,
            evidencia: format!("conv:codex:s1#m{numero}"),
        })
        .collect();
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
    assert!(linea.contains("pruebas: 12 pasaron"), "{linea}");
    assert!(salida.contains("pasó: test_numero_01.py"), "{salida}");
    assert!(salida.contains("pasó: test_numero_10.py"), "{salida}");
    assert!(!salida.contains("test_numero_11.py"), "{salida}");
    assert!(!salida.contains("test_numero_12.py"), "{salida}");
    assert!(salida.contains(&format!("… y 2 más: /e/atlas/{}", cambio.id)), "{salida}");
}

#[test]
fn verificacion_mcp_sin_archivos_de_prueba_usa_el_comando_sin_rutas_y_corto() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio con comando largo", "", "");
    let mut cambio = cambio_de(&acta, "Cambio con comando largo", &[]);
    cambio.verificacion.pruebas = vec![Prueba {
        que: format!(
            r"D:\Ejemplo\herramientas\python.exe -m herramientas.verificar --configuracion D:\Ejemplo\proyecto\config\ajustes.toml {}",
            "detalle ".repeat(20)
        ),
        donde: "local".into(),
        resultado: ResultadoPrueba::Paso,
        evidencia: "conv:codex:s1#m7".into(),
    }];
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let detalle = salida.lines().find(|linea| linea.contains("ajustes.toml")).unwrap();
    assert!(detalle.contains("pasó: python -m herramientas.verificar"), "{detalle}");
    assert!(!detalle.contains("python.exe"), "{detalle}");
    assert!(!detalle.contains(r"D:\Ejemplo"), "{detalle}");
    let nombre = detalle
        .trim()
        .trim_start_matches("- pasó: ")
        .trim_end_matches(" (conv:codex:s1#m7)");
    assert!(nombre.chars().count() <= 80, "{nombre} mide {}", nombre.chars().count());
}

#[test]
fn verificacion_mcp_con_comandos_guardados_escapados_y_cortados() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio con comandos escapados", "", "");
    let mut cambio = cambio_de(&acta, "Cambio con comandos escapados", &[]);
    // Como quedan los comandos en la biblioteca: escapados como en JSON y a veces cortados.
    let casos: [(ResultadoPrueba, &str, &str, &str); 5] = [
        (
            ResultadoPrueba::Paso,
            r##""Set-Location \"D:\\Ejemplo\\app\"; D:\\Ejemplo\\venv\\Scripts\\python.exe -m pytest -q tests\\test_alpha.py tests\\test_beta.py tests\\test_gamma.py -k "##,
            "conv:codex:s1#m1",
            "pasó: test_alpha.py, test_beta.py, test_gamma.py (conv:codex:s1#m1)",
        ),
        (
            ResultadoPrueba::Paso,
            r##""Set-Location \"D:\\Ejemplo\\app\"; D:\\Ejemplo\\venv\\Scripts\\python.exe -m pytest -q tests\\test_alpha.py tests\\test_delta.py te"##,
            "conv:codex:s1#m2",
            "pasó: test_alpha.py, test_delta.py (conv:codex:s1#m2)",
        ),
        (
            ResultadoPrueba::NoConcluyente,
            r##""Set-Location \"D:\\Ejemplo\\app\"; D:\\Ejemplo\\venv\\Scripts\\python.exe -m pytest -q tests\\test_alpha.py tests\\test_beta.py tests\\test_"##,
            "conv:codex:s1#m3",
            "no concluyente: test_alpha.py, test_beta.py (conv:codex:s1#m3)",
        ),
        (
            ResultadoPrueba::Paso,
            r##""Push-Location \"D:\\Ejemplo\\servicio\"\n& \"D:\\Ejemplo\\.venv\\Scripts\\python.exe\" -m unittest discover -p \"test_*modulo*.py\" -q\nPop-Location"##,
            "conv:codex:s1#m4",
            "pasó: unittest discover test_*modulo*.py (conv:codex:s1#m4)",
        ),
        (
            ResultadoPrueba::Fallo,
            r##""Write-Host \"=== WEB TESTS ===\" ; Push-Location \"D:\\Ejemplo\\web\"; npm.cmd test; $rc = $LASTEXITCODE; Pop-Location"##,
            "conv:codex:s1#m5",
            "falló: npm test (conv:codex:s1#m5)",
        ),
    ];
    cambio.verificacion.pruebas = casos
        .iter()
        .map(|(resultado, que, evidencia, _)| Prueba {
            que: (*que).into(),
            donde: "local".into(),
            resultado: resultado.clone(),
            evidencia: (*evidencia).into(),
        })
        .collect();
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    for (_, _, _, esperado) in &casos {
        assert!(salida.lines().any(|linea| linea.contains(esperado)), "{esperado}:\n{salida}");
    }
    assert!(!salida.contains("Set-Location"), "{salida}");
    assert!(!salida.contains("Push-Location"), "{salida}");
    assert!(!salida.contains("Pop-Location"), "{salida}");
    assert!(!salida.contains("Write-Host"), "{salida}");
    assert!(!salida.contains(r"D:\Ejemplo"), "{salida}");
    assert!(!salida.contains(r"tests\test_alpha"), "{salida}");
    assert!(!salida.contains(r"test_delta.py te"), "{salida}");
    assert!(!salida.contains("python.exe"), "{salida}");
    assert!(!salida.contains("npm.cmd"), "{salida}");
}

#[test]
fn verificacion_mcp_reconstruida_sale_limpia_aunque_su_fuente_sea_un_extracto() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio reconstruido limpio", "", "");
    let mut cambio = cambio_de(&acta, "Cambio reconstruido limpio", &[]);
    cambio.origen = Origen::Reconstruido;
    cambio.verificacion.pruebas = vec![Prueba {
        que: r##""Set-Location \"D:\\Ejemplo\\app\"; D:\\Ejemplo\\venv\\Scripts\\python.exe -m pytest -q tests\\test_alpha.py tests\\test_beta.py"##
            .into(),
        donde: "local".into(),
        resultado: ResultadoPrueba::Paso,
        // En las reconstruidas la evidencia es el extracto de salida, no una referencia.
        evidencia: r"D:\Ejemplo\proyecto\tests\test_alpha.py::test_caso PASSED".into(),
    }];
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    assert!(
        salida.contains("pasó: test_alpha.py, test_beta.py (test_alpha.py::test_caso PASSED)"),
        "{salida}"
    );
    assert!(!salida.contains(r"D:\Ejemplo"), "{salida}");
    assert!(!salida.contains(r"tests\test_alpha"), "{salida}");
}

#[test]
fn ubicacion_muestra_solo_la_carpeta_cuando_no_hay_rama_ni_integracion() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio ubicado", "", "");
    let mut cambio = cambio_de(&acta, "Cambio ubicado", &[]);
    cambio.ubicacion.rama = None;
    cambio.ubicacion.integracion = EstadoIntegracion::Desconocido;
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
    assert!(linea.contains("carpeta D:/proyecto · pruebas: pasó"), "{linea}");
    assert!(!linea.contains("sin rama"), "{linea}");
    assert!(!linea.contains("integración"), "{linea}");
    assert!(!linea.contains("desconocido"), "{linea}");
}

#[test]
fn ubicacion_muestra_la_rama_y_la_integracion_cuando_se_conocen() {
    let (_temporal, estado) = entorno(None);
    let acta = guardar_acta_del_dia(&estado, 5, "Cambio ubicado con rama", "", "");
    let mut cambio = cambio_de(&acta, "Cambio ubicado con rama", &[]);
    cambio.ubicacion.rama = Some("rama-ejemplo".into());
    cambio.ubicacion.integracion = EstadoIntegracion::EnRama;
    estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();
    let linea = salida.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
    assert!(
        linea.contains("carpeta D:/proyecto, rama rama-ejemplo, integración en rama"),
        "{linea}"
    );
}

const CANARIO: &str = "ghp_CANARIOabcdefghijklmnopqrstuvwxyz0123";

fn fecha_de_prueba() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 5, 15, 30, 12).unwrap()
}

fn idea_de_prueba() -> Idea {
    Idea {
        id: "I-0000abcd".into(),
        proyecto: PROYECTO.into(),
        titulo: "Cachear el índice".into(),
        estado: EstadoIdea::AMedias,
        componentes: vec!["motor".into()],
        fecha: fecha_de_prueba(),
        actualizada: fecha_de_prueba(),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m3".into(), "commit:abc1234".into()],
        revisada: false,
    }
}

fn decision_de_prueba() -> Decision {
    Decision {
        id: "D-0000abcd".into(),
        proyecto: PROYECTO.into(),
        titulo: "Usar SQLite como índice".into(),
        estado: EstadoDecision::Vigente,
        componentes: vec!["indice".into()],
        fecha: fecha_de_prueba(),
        actualizada: fecha_de_prueba(),
        origen: Origen::Reconstruido,
        fuentes: vec!["commit:abc1234".into()],
        revisada: false,
    }
}

fn pagina_de_prueba() -> PaginaComponente {
    PaginaComponente {
        proyecto: PROYECTO.into(),
        componente: "motor".into(),
        actualizada: fecha_de_prueba(),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m3".into()],
        incorporados: Vec::new(),
    }
}

/// Guarda en la biblioteca y en el índice una idea, una decisión y una página de componente.
fn guardar_e_indexar_los_tres_tipos(estado: &Estado) {
    let (idea, decision, pagina) = (idea_de_prueba(), decision_de_prueba(), pagina_de_prueba());
    let biblioteca = &estado.biblioteca;
    biblioteca.guardar_idea(&idea, "Guardar el resultado de cada consulta.", "reconstructor").unwrap();
    biblioteca.guardar_decision(&decision, "Una sola base local sin servidor.", "reconstructor").unwrap();
    biblioteca.guardar_componente(&pagina, "El motor decide los turnos.", "reconstructor").unwrap();
    for documento in [
        doc_de_idea(&idea, "Guardar el resultado de cada consulta."),
        doc_de_decision(&decision, "Una sola base local sin servidor."),
        doc_de_componente(&pagina, "El motor decide los turnos."),
    ] {
        estado.indice.indexar(&documento).unwrap();
    }
}

#[test]
fn leer_idea_por_id() {
    let (_temporal, estado) = entorno(None);
    guardar_e_indexar_los_tres_tipos(&estado);

    let completo = leer(&estado, "I-0000abcd", "completo").unwrap();
    let resumen = leer(&estado, "I-0000abcd", "resumen").unwrap();

    assert!(completo.starts_with("I-0000abcd · idea · atlas · "), "{completo}");
    assert!(completo.contains("Cachear el índice"), "{completo}");
    assert!(completo.contains("Estado: a medias"), "{completo}");
    assert!(completo.contains("Guardar el resultado de cada consulta."), "{completo}");
    assert!(resumen.contains("Estado: a medias"), "{resumen}");
}

#[test]
fn leer_decision_y_componente_por_id() {
    let (_temporal, estado) = entorno(None);
    guardar_e_indexar_los_tres_tipos(&estado);

    let decision = leer(&estado, "D-0000abcd", "completo").unwrap();
    let pagina = leer(&estado, "COMP:atlas:motor", "completo").unwrap();

    assert!(decision.starts_with("D-0000abcd · decisión · atlas · "), "{decision}");
    assert!(decision.contains("Usar SQLite como índice"), "{decision}");
    assert!(decision.contains("Estado: vigente"), "{decision}");
    assert!(decision.contains("Una sola base local sin servidor."), "{decision}");
    assert!(pagina.starts_with("COMP:atlas:motor · componente · atlas · "), "{pagina}");
    assert!(pagina.contains("El motor decide los turnos."), "{pagina}");
}

#[test]
fn leer_fuentes_de_idea_decision_y_componente_lista_las_del_documento() {
    let (_temporal, estado) = entorno(None);
    guardar_e_indexar_los_tres_tipos(&estado);

    for (id, esperadas) in [
        ("I-0000abcd", vec!["conv:codex:s1#m3", "commit:abc1234"]),
        ("D-0000abcd", vec!["commit:abc1234"]),
        ("COMP:atlas:motor", vec!["conv:codex:s1#m3"]),
    ] {
        let salida = leer(&estado, id, "fuentes").unwrap();
        // La primera línea es el encabezado; el resto son las fuentes.
        assert_eq!(salida.lines().skip(1).collect::<Vec<_>>(), esperadas, "{id}");
    }
}

#[test]
fn leer_fuentes_de_una_idea_sin_fuentes_lo_dice() {
    let (_temporal, estado) = entorno(None);
    let mut idea = idea_de_prueba();
    idea.fuentes.clear();
    estado.biblioteca.guardar_idea(&idea, "Sin citas.", "reconstructor").unwrap();
    estado.indice.indexar(&doc_de_idea(&idea, "Sin citas.")).unwrap();

    let salida = leer(&estado, "I-0000abcd", "fuentes").unwrap();

    assert!(salida.ends_with("(sin fuentes explícitas registradas)"), "{salida}");
}

#[test]
fn documentos_nuevos_estan_en_el_indice_con_su_tipo_y_su_ruta() {
    let idea = doc_de_idea(&idea_de_prueba(), "Cuerpo.");
    let decision = doc_de_decision(&decision_de_prueba(), "Cuerpo.");
    let pagina = doc_de_componente(&pagina_de_prueba(), "Cuerpo.");

    assert_eq!((idea.id.as_str(), idea.tipo), ("I-0000abcd", TipoDoc::Idea));
    assert_eq!((decision.id.as_str(), decision.tipo), ("D-0000abcd", TipoDoc::Decision));
    assert_eq!((pagina.id.as_str(), pagina.tipo), ("COMP:atlas:motor", TipoDoc::Componente));
    assert_eq!(idea.ruta, "ideas/I-0000abcd.md");
    assert_eq!(decision.ruta, "decisiones/D-0000abcd.md");
    assert_eq!(pagina.ruta, "componentes/motor.md");
    assert_eq!(idea.titulo, "Cachear el índice");
    assert!(idea.proyecto == PROYECTO && decision.proyecto == PROYECTO && pagina.proyecto == PROYECTO);
}

#[test]
fn el_cuerpo_indexado_empieza_con_el_estado_legible() {
    for (estado, texto) in [
        (EstadoIdea::Hecha, "hecha"),
        (EstadoIdea::AMedias, "a medias"),
        (EstadoIdea::Abandonada, "abandonada"),
        (EstadoIdea::Enterrada, "enterrada"),
    ] {
        let mut idea = idea_de_prueba();
        idea.estado = estado;
        let cuerpo = doc_de_idea(&idea, "Texto de la idea.").cuerpo;
        assert_eq!(cuerpo, format!("Estado: {texto}\n\nTexto de la idea."));
    }
    for (estado, texto) in [
        (EstadoDecision::Vigente, "vigente"),
        (EstadoDecision::Descartada, "descartada"),
    ] {
        let mut decision = decision_de_prueba();
        decision.estado = estado;
        let cuerpo = doc_de_decision(&decision, "Texto de la decisión.").cuerpo;
        assert_eq!(cuerpo, format!("Estado: {texto}\n\nTexto de la decisión."));
    }
}

#[test]
fn documentos_nuevos_se_indexan_sin_secretos() {
    let mut idea = idea_de_prueba();
    idea.titulo = format!("Probar con {CANARIO}");
    let cuerpo = format!("El token era {CANARIO}.");

    let documentos = [
        doc_de_idea(&idea, &cuerpo),
        doc_de_decision(&decision_de_prueba(), &cuerpo),
        doc_de_componente(&pagina_de_prueba(), &cuerpo),
    ];

    for documento in documentos {
        assert!(!documento.titulo.contains("CANARIO") && !documento.cuerpo.contains("CANARIO"));
        assert!(documento.cuerpo.contains("[secreto eliminado"), "{}", documento.cuerpo);
    }
}

#[test]
fn buscar_filtra_por_tipo_idea() {
    let (_temporal, estado) = entorno(None);
    guardar_e_indexar_los_tres_tipos(&estado);
    estado
        .indice
        .indexar(&doc_de_idea(&Idea { id: "I-1111aaaa".into(), ..idea_de_prueba() }, "La base local importa."))
        .unwrap();

    let mut pedido = consulta("base local");
    assert_eq!(buscar(&estado, pedido.clone()).unwrap().lines().count(), 2);
    pedido.tipo = Some(TipoDoc::Idea);
    let solo_ideas = buscar(&estado, pedido.clone()).unwrap();
    assert_eq!(solo_ideas.lines().count(), 1, "{solo_ideas}");
    assert!(solo_ideas.starts_with("I-1111aaaa · idea · "), "{solo_ideas}");
    pedido.tipo = Some(TipoDoc::Decision);
    let solo_decisiones = buscar(&estado, pedido.clone()).unwrap();
    assert!(solo_decisiones.starts_with("D-0000abcd · decisión · "), "{solo_decisiones}");
    pedido.texto = "turnos".into();
    pedido.tipo = Some(TipoDoc::Componente);
    let solo_componentes = buscar(&estado, pedido).unwrap();
    assert!(solo_componentes.starts_with("COMP:atlas:motor · componente · "), "{solo_componentes}");
}

fn configuracion(raiz: &Path) -> Config {
    Config {
        idioma: alejandria::config::Idioma::Es,
        servidor: ConfigServidor { direccion: "127.0.0.1:0".into(), token_env: None },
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
        exclusiones: ConfigExclusiones { patrones: Vec::new(), patrones_pruebas: Vec::new() },
        escriba: None,
    }
}

/// Una aplicación completa (biblioteca, índice y vigilante) con el proyecto `atlas` registrado.
fn aplicacion(raiz: &Path) -> App {
    let carpeta = raiz.join("datos/biblioteca").join(PROYECTO);
    fs::create_dir_all(&carpeta).unwrap();
    fs::write(carpeta.join("proyecto.toml"), format!("nombre = \"Atlas\"\nslug = \"{PROYECTO}\"\n")).unwrap();
    app::armar(
        &configuracion(raiz),
        raiz,
        &raiz.join("hogar-falso"),
        Arc::new(ProveedorFijo::nuevo(Vec::new())),
    )
    .unwrap()
}

/// Base del criterio 3 de la sección 6: el índice se reconstruye por completo desde los Markdown.
#[test]
fn reindexar_recupera_ideas_decisiones_y_componentes() {
    let temporal = TempDir::new().unwrap();
    let aplicacion = aplicacion(temporal.path());
    guardar_e_indexar_los_tres_tipos(&aplicacion.estado);
    let indice = &aplicacion.estado.indice;
    indice.borrar_todo().unwrap();
    for id in ["I-0000abcd", "D-0000abcd", "COMP:atlas:motor"] {
        assert!(indice.obtener(id).unwrap().is_none(), "{id} debería haberse borrado");
    }

    let cantidad = app::reindexar(&aplicacion).unwrap();

    assert_eq!(cantidad, 3);
    for (id, tipo, fragmento) in [
        ("I-0000abcd", TipoDoc::Idea, "Estado: a medias"),
        ("D-0000abcd", TipoDoc::Decision, "Estado: vigente"),
        ("COMP:atlas:motor", TipoDoc::Componente, "El motor decide los turnos."),
    ] {
        let documento = indice.obtener(id).unwrap().unwrap_or_else(|| panic!("falta {id}"));
        assert_eq!(documento.tipo, tipo);
        assert!(documento.cuerpo.contains(fragmento), "{id}: {}", documento.cuerpo);
        let mut pedido = consulta(fragmento.trim_start_matches("Estado: "));
        pedido.tipo = Some(tipo);
        assert!(buscar(&aplicacion.estado, pedido).unwrap().contains(id), "{id}");
        assert!(leer(&aplicacion.estado, id, "completo").unwrap().contains(fragmento));
    }
}

#[test]
fn borrar_documento_quita_el_texto_y_el_historial_de_archivos() {
    let (_temporal, estado) = entorno(None);
    guardar_e_indexar_los_tres_tipos(&estado);
    let acta = guardar_acta_del_dia(&estado, 5, "Trabajo", "", "");
    let cambio = Cambio {
        archivos: vec![ArchivoTocado { ruta: "src/lib.rs".into(), fuente: FuenteArchivo::Git }],
        ..cambio_de(&acta, "Cambio con archivos", &["commit:abc1234"])
    };
    estado.indice.indexar(&doc_de_cambio(&cambio, "Texto.")).unwrap();
    estado
        .indice
        .registrar_archivos(&cambio.id, PROYECTO, &cambio.archivos, "2026-12-05T12:00:00Z")
        .unwrap();
    assert_eq!(estado.indice.historial_archivo(PROYECTO, "src/lib.rs").unwrap().len(), 1);

    estado.indice.borrar_documento(&cambio.id).unwrap();
    estado.indice.borrar_documento("I-0000abcd").unwrap();
    estado.indice.borrar_documento("I-no-existe").unwrap();

    assert!(estado.indice.obtener(&cambio.id).unwrap().is_none());
    assert!(estado.indice.obtener("I-0000abcd").unwrap().is_none());
    assert!(estado.indice.historial_archivo(PROYECTO, "src/lib.rs").unwrap().is_empty());
    assert!(buscar(&estado, consulta("consulta")).unwrap().starts_with("No encontré"));
    // Los demás documentos siguen en su sitio.
    assert!(estado.indice.obtener("D-0000abcd").unwrap().is_some());
    assert!(buscar(&estado, consulta("sqlite")).unwrap().starts_with("D-0000abcd"));
}

/// Una idea `a_medias` cuya fecha de actualización es el día indicado de diciembre de 2026.
fn idea_a_medias(numero: u32, dia: u32) -> Idea {
    let fecha = Utc.with_ymd_and_hms(2026, 12, dia, 12, 0, 0).unwrap();
    Idea {
        id: format!("I-0000a00{numero}"),
        titulo: format!("Idea número {numero}"),
        fecha,
        actualizada: fecha,
        ..idea_de_prueba()
    }
}

fn guardar_idea_de_prueba(estado: &Estado, idea: &Idea) {
    estado.biblioteca.guardar_idea(idea, "Texto de la idea.", "reconstructor").unwrap();
    estado.indice.indexar(&doc_de_idea(idea, "Texto de la idea.")).unwrap();
}

fn guardar_pagina_de_prueba(estado: &Estado, componente: &str) {
    let pagina = PaginaComponente { componente: componente.into(), ..pagina_de_prueba() };
    estado.biblioteca.guardar_componente(&pagina, "Página del componente.", "reconstructor").unwrap();
}

#[test]
fn donde_quedamos_muestra_ideas_a_medias_y_componentes() {
    let (_temporal, estado) = entorno(None);
    // Cuatro ideas a medias: solo entran las tres de `actualizada` más reciente.
    for (numero, dia) in [(1, 1), (2, 2), (3, 3), (4, 4)] {
        guardar_idea_de_prueba(&estado, &idea_a_medias(numero, dia));
    }
    // Una idea hecha, la más reciente de todas, no es "a medias" y no debe aparecer.
    guardar_idea_de_prueba(&estado, &Idea {
        id: "I-0000ffff".into(),
        titulo: "Idea ya terminada".into(),
        estado: EstadoIdea::Hecha,
        actualizada: Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap(),
        ..idea_de_prueba()
    });
    guardar_pagina_de_prueba(&estado, "motor");
    guardar_pagina_de_prueba(&estado, "indice");
    // Un cambio reconstruido y otro que viene de un acta: solo el primero lleva la marca.
    let acta_vieja = guardar_acta_del_dia(&estado, 5, "Trabajo reconstruido", "", "");
    let reconstruido = Cambio { origen: Origen::Reconstruido, ..cambio_de(&acta_vieja, "Cambio reconstruido", &["commit:abc1234"]) };
    estado.biblioteca.guardar_cambio(&reconstruido, "Detalle", "escriba").unwrap();
    let acta_nueva = guardar_acta_del_dia(&estado, 6, "Trabajo normal", "", "");
    let normal = cambio_de(&acta_nueva, "Cambio normal", &["acta:A-1"]);
    estado.biblioteca.guardar_cambio(&normal, "Detalle", "escriba").unwrap();

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.chars().count() <= 6000, "mide {}", salida.chars().count());
    let ideas = seccion(&salida, "Ideas a medias");
    let lineas: Vec<_> = ideas.lines().filter(|linea| linea.starts_with("- ")).collect();
    assert_eq!(lineas.len(), 3, "{ideas}");
    for (linea, numero) in lineas.iter().zip([4, 3, 2]) {
        assert!(linea.starts_with(&format!("- I-0000a00{numero} · Idea número {numero}")), "{linea}");
        assert!(linea.ends_with(" (reconstruido)"), "{linea}");
    }
    assert!(!salida.contains("I-0000a001"), "la idea más antigua no cabe:\n{salida}");
    assert!(!salida.contains("I-0000ffff"), "una idea hecha no es 'a medias':\n{salida}");
    assert!(
        salida.lines().any(|linea| linea == "Componentes: indice, motor (leer COMP:atlas:<c>)"),
        "{salida}",
    );
    let cambios = seccion(&salida, "Últimos cambios");
    let con_marca: Vec<_> = cambios.lines().filter(|linea| linea.contains("(reconstruido)")).collect();
    assert_eq!(con_marca.len(), 1, "{cambios}");
    assert!(con_marca[0].starts_with(&format!("- {} · ", reconstruido.id)), "{}", con_marca[0]);
    assert!(!cambios.lines().any(|linea| linea.contains(&normal.id) && linea.contains("(reconstruido)")));
}

#[test]
fn donde_quedamos_sin_ideas_a_medias_ni_componentes_no_agrega_secciones() {
    let (_temporal, estado) = entorno(None);
    guardar_idea_de_prueba(&estado, &Idea { estado: EstadoIdea::Abandonada, ..idea_a_medias(1, 1) });
    guardar_acta_del_dia(&estado, 5, "Trabajo", "", "");

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(!salida.contains("Ideas a medias"), "{salida}");
    assert!(!salida.contains("Componentes:"), "{salida}");
    assert!(!salida.contains("(reconstruido)"), "{salida}");
}

#[test]
fn donde_quedamos_con_ideas_y_componentes_sigue_dentro_del_tope() {
    let (_temporal, estado) = entorno(None);
    let ficha = format!("# Atlas\n\n{}", "Avance del proyecto.\n\n".repeat(350));
    estado.biblioteca.guardar_ficha(PROYECTO, &ficha, "escriba").unwrap();
    for dia in 1..=9 {
        let mut acta = acta_del_dia(dia, "Detalle libre", "", "");
        acta.por_que = "motivo del cambio ".repeat(25);
        let titulo = format!("Cambio del día {dia} {}", "á".repeat(103));
        guardar_cambio_r8(&estado, acta, &titulo, true);
    }
    for (numero, dia) in [(1, 1), (2, 2), (3, 3), (4, 4)] {
        let idea = Idea { titulo: format!("Idea {numero} {}", "larga ".repeat(80)), ..idea_a_medias(numero, dia) };
        guardar_idea_de_prueba(&estado, &idea);
    }
    for numero in 0..60 {
        guardar_pagina_de_prueba(&estado, &format!("componente-con-nombre-largo-{numero:02}"));
    }

    let salida = donde_quedamos(&estado, PROYECTO).unwrap();

    assert!(salida.chars().count() <= 6000, "mide {}", salida.chars().count());
    for titulo in ["Pendiente", "Avisos"] {
        assert!(salida.contains(&format!("## {titulo}\n")), "falta {titulo}:\n{salida}");
    }
    let ideas = seccion(&salida, "Ideas a medias");
    assert_eq!(ideas.lines().filter(|linea| linea.starts_with("- ")).count(), 3, "{ideas}");
    assert!(ideas.lines().filter(|linea| linea.starts_with("- ")).all(|linea| linea.chars().count() <= 200), "{ideas}");
    let componentes = salida.lines().find(|linea| linea.starts_with("Componentes: ")).unwrap();
    assert!(componentes.chars().count() <= 480, "{componentes}");
    assert!(componentes.contains(", … (leer COMP:atlas:<c>)"), "{componentes}");
}

#[test]
fn registrar_acta_normaliza_sesion_vacia_a_none() {
    let (temporal, estado) = entorno(None);
    let carpeta = temporal.path().join("proyecto").to_string_lossy().replace('\\', "/");

    registrar_acta(
        &estado,
        "codex-cli",
        ParamsActa {
            proyecto: PROYECTO.into(),
            modelo: "gpt-5".into(),
            carpeta,
            que_hice: "Trabajo de prueba".into(),
            por_que: "Verificar sesión vacía".into(),
            verificacion: String::new(),
            pendiente: String::new(),
            archivos: None,
            ideas: None,
            sesion: Some("   ".into()),
        },
    )
    .unwrap();

    let actas = estado.biblioteca.listar_actas(PROYECTO).unwrap();
    assert_eq!(actas.len(), 1);
    assert_eq!(actas[0].sesion, None);
}
